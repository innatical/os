#!/usr/bin/env python3
"""Builds this checkout and installs it on servers over ssh, one at a time, stopping at the first that isn't healthy.

Servers are ssh addresses like root@server. Without any, they come from dev/servers, one per line.
List the cluster's leader last."""

import argparse
import json
import os
import re
import shlex
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LISTED = ROOT / "dev/servers"
BUILDS = ROOT / "target/servers"
KEPT = 5
ARCHES = ("x86_64", "aarch64")
SETTLE = 10
STATUS = "curl -skf -m 5 https://localhost:8090/api/status || curl -sf -m 5 http://localhost:8090/api/status"
LOOK = f"uname -m; id -u; innos version; systemctl is-active innos; systemctl show -P NRestarts innos; {STATUS}"


def stop(text):
    sys.exit(f"error: {text}")


def parse(version):
    found = re.fullmatch(r"v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+.*)?", version)
    if not found:
        return None
    numbers, before = tuple(map(int, found.groups()[:3])), found[4]
    parts = tuple((0, int(part), "") if part.isdigit() else (1, 0, part) for part in before.split(".")) if before else ()
    return numbers, not before, parts


def next_version(versions):
    """One that's newer than all of these, and older than the release that comes after them."""
    (major, minor, patch), _, parts = max(filter(None, map(parse, versions)))
    if parts[:1] != ((1, 0, "beta"),):
        return f"{major}.{minor}.{patch + 1}-beta.0.1"
    words = [str(number) if not word else word for _, number, word in parts]
    if len(words) > 2 and words[-1].isdigit():
        words[-1] = str(int(words[-1]) + 1)
    else:
        words.append("1")
    return f"{major}.{minor}.{patch}-{'.'.join(words)}"


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip()


def ssh(server, script, stdin=None):
    return subprocess.run(["ssh", "-o", "ConnectTimeout=10", server, script], stdin=stdin, capture_output=True, text=True)


def look(server):
    done = ssh(server, LOOK)
    said = done.stdout.splitlines()
    if len(said) < 5:
        raise RuntimeError(done.stderr.strip() or "innos isn't installed on it")
    try:
        answers = "setup_required" in json.loads("".join(said[5:]))
    except ValueError:
        answers = False
    return {"arch": said[0], "root": said[1] == "0", "version": said[2], "active": said[3] == "active", "restarts": said[4], "answers": answers}


def healthy(seen):
    return seen["active"] and seen["answers"]


def logged(name, *commands, env):
    log = BUILDS / f"{name}.log"
    with open(log, "w") as out:
        for command in commands:
            if subprocess.run(command, cwd=ROOT, env=env, stdout=out, stderr=out).returncode:
                print(*log.read_text().splitlines()[-40:], sep="\n", file=sys.stderr)
                stop(f"{command[0]} failed; the whole log is in {log.relative_to(ROOT)}")


def archive(version, arch):
    return BUILDS / f"innos-server-{version}-{arch}.tar.gz"


def build(version, arches, keep_ui):
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    env = os.environ | {"INNOS_VERSION": version, "COPYFILE_DISABLE": "1"}
    env |= {f"CARGO_TARGET_{arch.upper()}_UNKNOWN_LINUX_MUSL_LINKER": "rust-lld" for arch in ARCHES}
    triples = [f"{arch}-unknown-linux-musl" for arch in arches]
    ui = BUILDS / "server-ui-dev"
    with ThreadPoolExecutor() as both:
        jobs = [
            *([] if keep_ui else [both.submit(logged, "ui", ["./scripts/web.sh", "web", str(ui)], env=env)]),
            both.submit(
                logged, "server", ["apps/build.sh"], ["./scripts/base2histogram.sh"],
                *[["cargo", "zigbuild", "--release", "--locked", "-p", "innos-server", "-p", "innos-cli", "--target", t] for t in triples],
                env=env,
            ),
        ]
        for job in jobs:
            job.result()
    for arch, triple in zip(arches, triples):
        subprocess.run(
            ["tar", "--no-xattrs", "-czf", archive(version, arch), "-C", target / triple / "release", "innos", "inn",
             "-C", ROOT / "packaging", "innos.service", "-C", ROOT, "LICENSE", "-C", BUILDS, ui.name],
            env=env, check=True)
    for old in sorted(BUILDS.glob("*.tar.gz"), key=lambda path: path.stat().st_mtime)[:-KEPT * len(arches)]:
        old.unlink()


def install(server, before, version):
    made = ssh(server, "mktemp -d /var/tmp/innos-install.XXXXXX")
    folder = made.stdout.strip()
    if made.returncode or not re.fullmatch(r"/var/tmp/innos-install\.\w+", folder):
        stop(f"{server}: couldn't make a folder: {made.stderr.strip()}")
    try:
        for file, name in ((ROOT / "install.sh", "install.sh"), (archive(version, before["arch"]), "innos.tar.gz")):
            with open(file, "rb") as data:
                sent = ssh(server, f"cat > {folder}/{name}", stdin=data)
            if sent.returncode:
                stop(f"{server}: couldn't upload {name}: {sent.stderr.strip()}")
        sudo = "" if before["root"] else "sudo "
        began = time.monotonic()
        terminal = ["-t"] if sudo and sys.stdin.isatty() else []
        done = subprocess.run(["ssh", *terminal, server, f"{sudo}sh {folder}/install.sh --connect {folder}/innos.tar.gz"])
        if done.returncode:
            stop(f"{server} didn't take {version}, and the servers after it weren't touched")
    finally:
        ssh(server, f"rm -rf {shlex.quote(folder)}")
    while True:
        try:
            seen = look(server)
        except RuntimeError as error:
            seen = {"version": str(error), "active": False, "answers": False}
        if healthy(seen):
            break
        if time.monotonic() - began > 90:
            stop(f"{server} isn't healthy after installing {version}: {seen}. Look at: ssh {server} journalctl -u innos")
        time.sleep(2)
    time.sleep(SETTLE)
    after = look(server)
    if not healthy(after) or after["version"] != version or after["restarts"] != seen["restarts"]:
        stop(f"{server} isn't healthy on {version}: {after}. Look at: ssh {server} journalctl -u innos")


def main():
    args = argparse.ArgumentParser(prog="just server update", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("servers", nargs="*")
    args.add_argument("--dirty", action="store_true", help="build changes that aren't committed too")
    args.add_argument("--keep-ui", action="store_true", help="reuse the web UI from the last build")
    args.add_argument("--build", action="store_true", help="only build, and install it later with --install")
    args.add_argument("--install", metavar="VERSION", help=f"install one of the last {KEPT} builds, such as to go back")
    args = args.parse_args()
    listed = LISTED.read_text().splitlines() if LISTED.exists() else []
    servers = args.servers or [line.strip() for line in listed if line.strip() and not line.startswith("#")]
    if not servers:
        stop(f"say which servers, like root@server, or list them in {LISTED.relative_to(ROOT)}")
    if any(server.startswith("-") for server in servers):
        stop("a server can't start with a dash")

    def first(server):
        try:
            return look(server)
        except RuntimeError as error:
            return error
    now = dict(zip(servers, map(first, servers)))
    for server, seen in now.items():
        if isinstance(seen, RuntimeError):
            stop(f"{server}: {seen}")
        print(f"{server} runs {seen['version']}{'' if healthy(seen) else ', and is NOT healthy'}")
        if seen["arch"] not in ARCHES:
            stop(f"{server} is {seen['arch']}, which innos doesn't support")
        if not healthy(seen) and not args.install:
            stop("every server has to be healthy first, unless you go back to an earlier build with --install")
    arches = sorted({seen["arch"] for seen in now.values()})

    BUILDS.mkdir(parents=True, exist_ok=True)
    version = args.install
    if version:
        for arch in arches:
            if not archive(version, arch).exists():
                kept = ", ".join(path.name for path in sorted(BUILDS.glob("*.tar.gz"))) or "none"
                stop(f"there's no build of {version} for {arch}; kept builds: {kept}")
    else:
        changed = git("status", "--short")
        if changed and not args.dirty:
            stop(f"these changes aren't committed; commit them, or build them too with --dirty:\n{changed}")
        # A release this checkout contains has to look older, or the servers would offer to go back to it.
        version = next_version([seen["version"] for seen in now.values()] + git("tag", "--merged", "HEAD", "-l", "v*").split())
        print(f"Building {version} from {git('log', '-1', '--format=%h %s')}{' with uncommitted changes' if changed else ''}", flush=True)
        if args.keep_ui and not (BUILDS / "server-ui-dev/boot.js").exists():
            stop("there's no web UI from an earlier build to keep")
        build(version, arches, args.keep_ui)
        if args.build:
            print(f"Built. Install it with: just server update --install {version}")
            return
    for server in servers:
        print(f"{server}: installing {version}", flush=True)
        install(server, now[server], version)
        print(f"{server}: healthy", flush=True)
    print(f"{len(servers)} server{'s run' if len(servers) != 1 else ' runs'} {version}")


if __name__ == "__main__":
    main()
