import re
import time
from pathlib import Path

from bed import check, until

BUSYBOX = "busybox:1.37"
RELEASES = {
    (engine.lower(), major): image
    for engine, major, image in re.findall(
        r'engine: Engine::(\w+),\s+major: "([\d.]+)",\s+image: "([^"]+)"',
        (Path(__file__).parents[2] / "crates/innos-server/src/databases.rs").read_text(),
    )
}
POSTGRES = RELEASES["postgres", "18"]


def suite():
    """scenario.part(name) splits a long suite, so its parts run at the same time on GitHub.
    What comes before the first part runs in each of them."""
    scenarios = []

    def scenario(title, when=lambda layout: True):
        def keep(body):
            scenarios.append((title, when, body))
            return body
        return keep

    scenario.parts = {}
    scenario.part = lambda name: scenario.parts.update({name: len(scenarios)})
    return scenarios, scenario


def web(name="web", text="hello", copies=1, extra="", health=True, port=8080):
    check_line = f'health = {{ http = "/", interval = "2s", retries = 2 }}' if health else ""
    return f"""
[services.{name}]
image = "{BUSYBOX}"
command = ["sh", "-c", "mkdir -p /tmp/w && echo {text} > /tmp/w/index.html && exec httpd -f -p {port} -h /tmp/w"]
port = {port}
copies = {copies}
init = true
{check_line}
{extra}
"""


def client(name="client", image=BUSYBOX, extra="", copies=1):
    return f"""
[services.{name}]
image = "{image}"
background = true
init = true
copies = {copies}
command = ["sleep", "infinity"]
{extra}
"""


def ask(bed, name, url, seconds=60, want=None):
    """What a running service gets back from a URL inside the cluster."""
    def got():
        text = bed.where(name)[0].inside(name, f"wget -qO- -T 5 {url}")
        return text if want is None or want in text else None
    return until(f"{name} to reach {url}{f' and see {want}' if want else ''}", got, seconds)


def watch(bed, service, script, seconds):
    """Runs script in a service every half second in the background; returns a function giving the failures."""
    where = bed.where(service)[0]
    where.inside(service, f"rm -f /tmp/seen; (end=$(($(date +%s) + {seconds})); while [ $(date +%s) -lt $end ]; do "
                          f"echo \"$(date +%s) $({script} 2>&1 | tail -n 1)\" >> /tmp/seen; sleep 0.5; done) >/dev/null 2>&1 &")
    return lambda: where.inside(service, "cat /tmp/seen").splitlines()


def psql(bed, query, service="client", url="$DATABASE_URL", check=True, via=None):
    where = via or bed.where(service)[0]
    return where.inside(service, f'psql "{url}" -AtX -v ON_ERROR_STOP=1 -c "{query}"', check=check, timeout=90)


def reachable(bed, service="client"):
    until("the service to reach its database", lambda: psql(bed, "select 1", service) == "1", 60)


def settled(bed, database="main", copies=2):
    until(f"every copy of {database} to run", lambda: len(bed.where(database)) == copies, 180)
    if copies > 1:
        bed.replicating(database)


def pause(seconds):
    time.sleep(seconds)
