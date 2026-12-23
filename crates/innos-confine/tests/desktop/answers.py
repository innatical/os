"""Prints what each app has been allowed, a line each."""
import glob
import json

for record in sorted(glob.glob("/var/lib/innos/permissions/1000/*.json")):
    print(json.dumps(json.load(open(record))["answers"], separators=(",", ":")))
