"""The Terraform provider against a real cluster."""

import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

from bed import check, until
from suites._shared import BUSYBOX, client, suite

LAYOUTS = ["single", "pair"]
STOP = True
scenarios, scenario = suite()

MAIN = """
terraform {
  required_providers {
    innos = { source = "innatical.cloud/terraform/innos" }
  }
}

variable "server" { type = string }
variable "fingerprint" { type = string }
variable "copies" { type = number }
variable "greeting" { type = string }

provider "innos" {
  server      = var.server
  fingerprint = var.fingerprint
}

resource "innos_service_secret" "greeting" {
  service = "app"
  name    = "GREETING"
  value   = var.greeting
}

resource "innos_deployment" "main" {
  source = provider::innos::toml({
    services = {
      app = {
        image      = "%s"
        background = true
        init       = true
        copies     = var.copies
        command    = ["sleep", "infinity"]
        secrets    = ["GREETING"]
      }
    }
    databases = {
      main = { engine = "redis" }
      pg   = { engine = "postgres", version = "18", logins = { analyst = { name = "shop", access = "read" } } }
    }
  })
  remove_on_destroy = true
  depends_on        = [innos_service_secret.greeting]
}

data "innos_database_login" "analyst" {
  database   = "pg"
  login      = "analyst"
  depends_on = [innos_deployment.main]
}

resource "innos_project_token" "shop" {
  project = "shop"
  name    = "ci"
}

output "login" {
  value     = data.innos_database_login.analyst
  sensitive = true
}

output "token" {
  value     = innos_project_token.shop.token
  sensitive = true
}
""" % BUSYBOX


def terraform(bed, *args, ok=(0,), **variables):
    if not hasattr(bed, "folder"):
        bed.folder = Path(tempfile.mkdtemp(prefix="innos-e2e-terraform-"))
        (bed.folder / "main.tf").write_text(MAIN)
        bed.vars = {"greeting": "hi", "copies": 1}
    bed.vars.update(variables)
    env = {**os.environ, "TF_IN_AUTOMATION": "1", "INNOS_TOKEN": bed.token,
           "TF_VAR_server": f"https://127.0.0.1:{bed.main.port}",
           "TF_VAR_fingerprint": bed.main.sh("innos fingerprint")}
    env.update({f"TF_VAR_{k}": str(v) for k, v in bed.vars.items()})
    tool = shutil.which("terraform") or shutil.which("tofu")
    done = subprocess.run([tool, *args], cwd=bed.folder, env=env, capture_output=True, text=True, timeout=600)
    check(done.returncode in ok, f"terraform {args[0]} exited {done.returncode}: {(done.stderr or done.stdout)[-1500:]}")
    return done


@scenario("an apply deploys everything and waits for it")
def apply(bed):
    terraform(bed, "init", "-input=false")
    terraform(bed, "apply", "-auto-approve", "-input=false")
    check(bed.view()["history"][0]["status"] == "done", "the apply came back before the release was done")
    check(bed.where("app")[0].inside("app", "printenv GREETING") == "hi", "the secret isn't there")
    out = json.loads(terraform(bed, "output", "-json").stdout)
    login = out["login"]["value"]
    check(login["password"] and login["database_name"] == "shop" and "BEGIN CERTIFICATE" in login["ca"], f"the login has {[k for k, v in login.items() if v]}")
    project = bed.main.request("PUT", "/api/dev/projects/shop", {"source": client("shop-app")}, out["token"]["value"])
    check(project.status == 200, f"the project token answered {project}")
    bed.main.api("DELETE", "/dev/projects/shop", token=bed.token)


@scenario("a second plan is empty")
def settled(bed):
    until("the project to go", lambda: not bed.where("shop-app"), 120)
    terraform(bed, "plan", "-detailed-exitcode", "-input=false")


@scenario("a change applies, and drift is noticed")
def change(bed):
    copies = min(2, bed.layout.workers)
    terraform(bed, "apply", "-auto-approve", "-input=false", greeting="hello", copies=copies)
    until("the new secret everywhere", lambda: all(s.inside("app", "printenv GREETING") == "hello" for s in bed.where("app")) and len(bed.where("app")) == copies, 120)
    bed.deploy(client("somebody-elses"))
    terraform(bed, "plan", "-detailed-exitcode", "-input=false", ok=(2,))
    terraform(bed, "apply", "-auto-approve", "-input=false")
    until("the drift to be undone", lambda: bed.where("app") and not bed.where("somebody-elses"), 120)


@scenario("a wrong fingerprint and a wrong token are refused")
def refused(bed):
    right = {"INNOS_TOKEN": bed.token, "TF_VAR_fingerprint": bed.main.sh("innos fingerprint")}
    for what, wrong in (("another certificate", {"TF_VAR_fingerprint": "ab" * 32}), ("a wrong token", {"INNOS_TOKEN": "innd_" + "x" * 40})):
        done = subprocess.run([shutil.which("terraform") or shutil.which("tofu"), "plan", "-input=false"], cwd=bed.folder, capture_output=True, text=True, timeout=120,
                              env={**os.environ, **right, **wrong, "TF_VAR_server": f"https://127.0.0.1:{bed.main.port}", "TF_VAR_greeting": "x", "TF_VAR_copies": "1"})
        check(done.returncode == 1, f"it planned with {what}")


@scenario("destroying takes the services away")
def destroy(bed):
    terraform(bed, "destroy", "-auto-approve", "-input=false")
    until("everything to go", lambda: not any(bed.where(n) for n in ("app", "main", "pg")), 180)
    shutil.rmtree(bed.folder)
