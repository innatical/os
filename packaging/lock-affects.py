import sys
import tomllib


def packages(path):
    with open(path, "rb") as file:
        return tomllib.load(file).get("package", [])


def entries(lock):
    return {
        (p["name"], p["version"] if "source" in p else None): repr(
            sorted((k, v) for k, v in p.items() if "source" in p or k != "version")
        )
        for p in lock
    }


def closure(lock, roots):
    deps = {}
    for p in lock:
        deps.setdefault(p["name"], set()).update(d.split()[0] for d in p.get("dependencies", []))
    seen, todo = set(), list(roots)
    while todo:
        name = todo.pop()
        if name not in seen:
            seen.add(name)
            todo.extend(deps.get(name, ()))
    return seen


old, new = packages(sys.argv[1]), packages(sys.argv[2])
roots = sys.argv[3:]
before, after = entries(old), entries(new)
changed = {name for key in before.keys() | after.keys() if before.get(key) != after.get(key) for name in [key[0]]}
used = closure(old, roots) | closure(new, roots)
sys.exit(0 if changed & used else 1)
