"""The deploy action with GitHub's own identity. Only runs inside a GitHub job with id-token: write."""

import os
import ssl
import subprocess
import tempfile

from bed import check, until
from suites._shared import client, suite

LAYOUTS = ["single"]
scenarios, scenario = suite()

SOURCE = client("action-app", extra='secrets = ["ACTION_SECRET"]')
PROJECT = os.environ.get("GITHUB_REPOSITORY", "/").split("/")[1].lower()
PRODUCTION, STAGING = f"{PROJECT}-action-app", f"{PROJECT}-staging-action-app"


def deploy(bed, source=SOURCE, environment=""):
    folder = tempfile.mkdtemp(prefix="innos-e2e-action-")
    with open(f"{folder}/innos.toml", "w") as out:
        out.write(source)
    with open(f"{folder}/ca.pem", "w") as out:
        out.write(ssl.get_server_certificate(("localhost", bed.main.port)))
    env = {**os.environ, "SSL_CERT_FILE": f"{folder}/ca.pem", "GITHUB_OUTPUT": f"{folder}/output", "ACTION_SECRET": "from-the-workflow",
           "INNOS_SERVER": f"https://localhost:{bed.main.port}", "INNOS_FILE": f"{folder}/innos.toml", "INNOS_AUDIENCE": "innos-e2e",
           "INNOS_PIN": "true", "INNOS_WAIT": "true", "INNOS_TIMEOUT": "5", "INNOS_ENVIRONMENT": environment}
    script = open("actions/deploy/deploy.py").read().replace('urllib.request.urlopen(request, timeout=30)', 'urllib.request.urlopen(request, timeout=30, context=PUBLIC)')
    script = f"import ssl\nPUBLIC = ssl.create_default_context(cafile={ssl.get_default_verify_paths().cafile!r})\n" + script
    return subprocess.run(["python3", "-Ic", script], env=env, capture_output=True, text=True, timeout=420)


def trust(owner, branch):
    return f'[deploy.github]\nowners = {{ owner = {owner} }}\nbranches = ["{branch}"]\naudience = "innos-e2e"\n'


@scenario("a repository deploys with its own identity, and only from a trusted owner and branch")
def identity(bed):
    if not os.environ.get("ACTIONS_ID_TOKEN_REQUEST_URL"):
        print("skipped: there's no GitHub identity here")
        return
    owner, ref = os.environ["GITHUB_REPOSITORY_OWNER_ID"], os.environ["GITHUB_REF"]
    branch = ref.removeprefix("refs/heads/")
    for source, why in ((trust(1, branch), "another owner"), (trust(owner, "some-other-branch"), "another branch")):
        bed.deploy(source)
        done = deploy(bed)
        check(done.returncode != 0, f"a deploy from {why} was taken")
    if not ref.startswith("refs/heads/"):
        return
    bed.deploy(trust(owner, branch))
    done = deploy(bed)
    check(done.returncode == 0, f"the action failed: {done.stdout[-600:]} {done.stderr[-600:]}")
    until("the service to have its secret", lambda: bed.where(PRODUCTION)[0].inside(PRODUCTION, "printenv ACTION_SECRET") == "from-the-workflow", 60)
    where = bed.where(PRODUCTION)[0]
    check("@sha256:" in where.sh(f"cat /var/lib/innos/services/{PRODUCTION}/compose.yaml"), "the image isn't pinned")


@scenario("one file deploys production and staging, and the staging branch can't deploy production")
def environments(bed):
    ref = os.environ.get("GITHUB_REF", "")
    if not os.environ.get("ACTIONS_ID_TOKEN_REQUEST_URL") or not ref.startswith("refs/heads/"):
        print("skipped: there's no branch with a GitHub identity here")
        return
    owner, branch = os.environ["GITHUB_REPOSITORY_OWNER_ID"], ref.removeprefix("refs/heads/")
    source = SOURCE + '\n[environments.staging.services.action-app.env]\nLEVEL = "staging"\n'
    bed.deploy(trust(owner, branch))
    done = deploy(bed, source)
    check(done.returncode == 0, f"production failed: {done.stdout[-600:]} {done.stderr[-600:]}")
    bed.deploy(trust(owner, "production-only") + f'environments = {{ staging = ["{branch}"] }}\n')
    done = deploy(bed, source, "staging")
    check(done.returncode == 0, f"staging failed: {done.stdout[-600:]} {done.stderr[-600:]}")
    until("staging to run with its own settings", lambda: bed.where(STAGING)[0].inside(STAGING, "printenv LEVEL") == "staging", 60)
    check(bed.where(PRODUCTION)[0].inside(PRODUCTION,"printenv LEVEL || true") == "", "production took staging's settings")
    done = deploy(bed, source)
    check(done.returncode != 0 and "github_not_trusted" in done.stdout, f"the staging branch deployed production: {done.stdout[-600:]}")
