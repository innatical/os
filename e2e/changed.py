"""Which suites a change needs. The first line that matches a file decides."""

import json
import re
import subprocess
import sys
import tempfile
from functools import cache

BROAD = "broad"
SERVER = "crates/innos-server/"
STORED = "databases engines backups recovery upgrade"
FIRST_OLDER = "de969b78918976343ae396464d3003a34b23ce8f"

RULES = [
    (r"e2e/suites/_shared\.py", BROAD),
    (r"e2e/hooks\.py", "observe"),
    (r"e2e/real\.py|\.github/workflows/real\.yml", ""),
    (r"e2e/systemd\.Dockerfile|packaging/innos\.service", "restarts"),
    (r"e2e/install\.sh|install\.sh", ""),
    (r"e2e/(run|changed|report)\.py|\.github/(workflows/e2e\.yml|actions/drill-image/.*)", "basics upgrade"),
    (r"e2e/", BROAD),
    (r"docker/(Dockerfile|drill\.Dockerfile|drill\.sh|start\.sh)", BROAD),
    (r"docker/postgres/", "databases backups"),
    (r"actions/deploy/", "github"),
    (r"crates/innos-cli/", "github growth apps"),
    (SERVER + r"tests/|.*/live_tests\.rs", ""),
    (SERVER + r"src/(offsite/whole|cluster/saved)\.rs|crates/innos-core/src/vault/copy\.rs", "whole"),
    (SERVER + r"src/(wake|forward|kept|deploy/(kept|limits|previews|room))\.rs", "apps"),
    (SERVER + r"src/(identity|traces|deploy/(identity|traces))\.rs", "domains"),
    (SERVER + r"src/deploy/scale\.rs", "apps deploys domains"),
    (SERVER + r"src/(databases|services/(backups|chunks|policy|policies)|offsite/|provision|deploy/backups|api/backups|copies)", STORED),
    (SERVER + r"src/(handover/|fleet\.rs)|crates/innos-core/src/(update|release)\.rs", "restarts"),
    (SERVER + r"src/services/boot\.rs", "restarts loss databases"),
    (SERVER + r"src/(lease|fence|cluster/lease)\.rs", "loss databases standbys engines restarts"),
    (SERVER + r"src/(certificates|cloudflare|dns|entry|public|project_tunnels|sites|tls|visitors|zones"
     r"|cluster/traffic|deploy/(address|dns|visitors))\.rs", "domains"),
    (SERVER + r"src/cluster/deploy\.rs", "deploys updates loss databases engines upgrade"),
    (SERVER + r"src/cluster/(about|leave|primary)\.rs", "basics deploys growth loss databases power upgrade"),
    (SERVER + r"src/cluster/", "basics growth loss databases power upgrade"),
    (SERVER + r"src/(deploy/|api/)?jobs\.rs", "jobs"),
    (SERVER + r"src/(deploy/git|github)\.rs", "github"),
    (SERVER + r"src/(events|service_api|api/v1|deploy/(api|hooks|outlet))\.", "observe jobs"),
    (SERVER + r"src/deploy/container\.rs", "deploys updates upgrade"),
    (SERVER + r"src/deploy/(rollout|gauge)\.rs", "deploys domains"),
    (SERVER + r"src/(space|emptying|services/images)\.rs", "deploys"),
    (SERVER + r"src/(outside|services/(gpus|disks|together)|deploy/(providers|disks|names|environments))\.rs", "deploys"),
    (SERVER + r"src/deploy/", "deploys updates power databases standbys engines jobs loss terraform upgrade"),
    (SERVER + r"src/(alerts|metrics|roles|audit|api/(alerts|metrics|roles|scope))\.rs", "observe"),
    (SERVER + r"src/probe\.rs", "observe updates"),
    (SERVER + r"src/(logbook/|services/logs)", "deploys observe"),
    (SERVER + r"src/(mesh|gate|mux)\.rs", "deploys updates domains databases loss restarts"),
    (SERVER + r"src/(autoscale/|tailscale/|packages/|api/packages|api/innatical_id|cloudflare|dav|embeds|linked|project_tunnels"
     r"|remote|server_ui|sync|terminal|tunnel|visits)", "basics"),
    (r"crates/innos-core/src/(app_services|downloads|linux|native|power|seats?|wallpaper)\.rs", "basics"),
    (r"Cargo\.lock", BROAD),
    (r"(crates/innos-(server|core|desktop-protocol)|patches/base2histogram)/|Cargo\.toml|\.cargo/|rust-toolchain\.toml", BROAD),
]


def needs(file):
    """The suites a file needs, or BROAD for a change that could break anything."""
    if own := re.fullmatch(r"e2e/suites/([a-z]\w*)\.py", file):
        return own[1]
    return next((suites for pattern, suites in RULES if re.match(pattern, file)), "")


def output(*args):
    done = subprocess.run(args, capture_output=True, text=True)
    if done.returncode:
        sys.exit(f"{' '.join(args)}: {done.stderr.strip()}")
    return done.stdout


def older():
    """The last server release before this commit, or where updating was first tested from when there's none since."""
    tags = output("git", "tag", "--list", "v*", "--contains", FIRST_OLDER, "--merged", "HEAD^", "--sort=-creatordate").split()
    return next((tag for tag in tags if "+" not in tag or "server" in tag.partition("+")[2].split(".")), FIRST_OLDER)


def lock_matters(ref):
    with tempfile.NamedTemporaryFile("w", suffix=".lock") as old:
        old.write(output("git", "show", f"{ref}:Cargo.lock"))
        old.flush()
        done = subprocess.run([sys.executable, "-I", "packaging/lock-affects.py", old.name, "Cargo.lock", "innos-server", "innos-cli"])
    return done.returncode != 1


@cache
def since(ref):
    """The suites that changes after ref need, including ones that aren't committed."""
    files = output("git", "diff", "--name-only", "--no-renames", ref, "--").splitlines()
    files += output("git", "ls-files", "--others", "--exclude-standard").splitlines()
    if "Cargo.lock" in files and not lock_matters(ref):
        files.remove("Cargo.lock")
    return {suite for file in files for suite in needs(file).split()}


def last_passes():
    """The commit each suite and layout last passed on, from the newest runs on GitHub."""
    get = lambda path: json.loads(output("gh", "api", f"repos/innatical/os/actions/{path}"))
    passes = {}
    for run in get("workflows/e2e.yml/runs?status=completed&branch=main&per_page=30")["workflow_runs"]:
        jobs = output("gh", "api", "--paginate", f"repos/innatical/os/actions/runs/{run['id']}/jobs?per_page=100",
                      "--jq", '.jobs[] | select(.conclusion == "success") | .name')
        for name in jobs.splitlines():
            passes.setdefault(name, run["head_sha"])
    return passes


def known(sha):
    return subprocess.run(["git", "cat-file", "-e", f"{sha}^{{commit}}"], capture_output=True).returncode == 0


def affected(every, quick, ref=""):
    """Broad changes run the quick layouts; the nightly run covers the rest."""
    passes = {} if ref else last_passes()

    def due(name):
        base = ref or passes.get(name)
        if not base or not (ref or known(base)):
            return True
        found = since(base)
        return re.split("[-:]", name)[0] in found or (BROAD in found and name in quick)

    return [name for name in every if due(name)]
