import argparse
import os
import sys


def parse():
    p = argparse.ArgumentParser()
    p.add_argument("--acks", nargs="+", required=True)
    p.add_argument("--present", required=True)
    p.add_argument("--cut", type=float, required=True)
    p.add_argument("--end", type=float, required=True)
    p.add_argument("--old", required=True)
    p.add_argument("--sync", choices=["true", "false"], required=True)
    p.add_argument("--takeover", choices=["required", "forbidden", "any"], default="any")
    p.add_argument("--fence-max", type=float)
    p.add_argument("--takeover-min", type=float)
    p.add_argument("--takeover-max", type=float)
    p.add_argument("--probe")
    p.add_argument("--hold-max", type=float, default=30)
    return p.parse_args()


def load_acks(paths, end):
    acks = []
    for path in paths:
        try:
            lines = open(path, errors="replace").read().splitlines()
        except FileNotFoundError:
            continue
        for line in lines:
            parts = line.split()
            if len(parts) == 5 and parts[0] == "ack":
                t = float(parts[3])
                if t <= end:
                    acks.append((t, parts[1], int(parts[2]), parts[4]))
    acks.sort()
    return acks


def same(a, b):
    try:
        return abs(float(a) - float(b)) < 1e-3
    except ValueError:
        return a == b


def main():
    a = parse()
    out = []

    def info(text):
        out.append(f"info {text}")

    def check(good, text_ok, text_bad):
        out.append(f"PASS {text_ok}" if good else f"FAIL {text_bad}")

    acks = load_acks(a.acks, a.end)
    present = set()
    readable = os.path.exists(a.present)
    if readable:
        for line in open(a.present, errors="replace"):
            parts = line.split()
            if len(parts) == 2 and parts[1].isdigit():
                present.add((parts[0], int(parts[1])))

    before = [x for x in acks if x[0] < a.cut]
    after = [x for x in acks if x[0] >= a.cut]
    old_after = [x for x in after if same(x[3], a.old)]
    others = [x for x in after if not same(x[3], a.old)]
    info(f"{len(before)} acks before the fault, {len(after)} after it, from {len({x[1] for x in acks})} clients")
    if not before:
        check(False, "", "no client acknowledged anything before the fault, so the drill proves nothing")

    times = [a.cut] + [x[0] for x in after] + [a.end]
    gap = max((b - c, c) for c, b in zip(times, times[1:]))
    info(f"the longest stretch without any ack was {gap[0]:.2f}s, from {gap[1] - a.cut:+.2f}s")

    takeover = others[0][0] - a.cut if others else None
    fence = old_after[-1][0] - a.cut if old_after else 0.0
    info(f"last ack from the old writer {fence:.2f}s after the fault" if old_after else "the old writer acknowledged nothing after the fault")
    info(f"first ack from a new writer {takeover:.2f}s after the fault" if takeover is not None else "no new writer acknowledged anything")

    if a.fence_max is not None:
        late = [x for x in old_after if x[0] - a.cut > a.fence_max]
        check(not late, f"the old writer stopped acknowledging within {a.fence_max:g}s ({fence:.2f}s)",
              f"the old writer acknowledged {len(late)} writes more than {a.fence_max:g}s after the fault, the last at {fence:.2f}s")

    if a.takeover == "required":
        check(takeover is not None, f"a new writer took writes {takeover or 0:.2f}s after the fault", "no new writer took writes")
    elif a.takeover == "forbidden":
        check(takeover is None, "writes stayed on the same writer", f"writes moved to another writer {takeover or 0:.2f}s after the fault")
    if takeover is not None:
        if a.takeover_min is not None:
            check(takeover >= a.takeover_min, f"the takeover waited for the lease ({takeover:.2f}s >= {a.takeover_min:g}s)",
                  f"a new writer took writes {takeover:.2f}s after the fault, before the {a.takeover_min:g}s lease ran out")
        if a.takeover_max is not None:
            check(takeover <= a.takeover_max, f"the takeover finished within {a.takeover_max:g}s",
                  f"the takeover took {takeover:.2f}s, more than {a.takeover_max:g}s")

    runs = []
    for x in after:
        if not runs or not same(runs[-1], x[3]):
            runs.append(x[3])
    back = [r for i, r in enumerate(runs) if any(same(r, s) for s in runs[:i])]
    overlap = [x for x in old_after if takeover is not None and x[0] > others[0][0]]
    check(not back and not overlap, "never two writers: acknowledgements moved from one writer to the next at most once each",
          f"two writers acknowledged writes at once: {len(overlap)} old-writer acks after the takeover, writer order {' -> '.join(runs)}")

    final = acks[-1][3] if acks else a.old
    if not readable:
        check(False, "", "couldn't read the rows back through the mesh, so lost writes weren't checked")
    missing = [x for x in acks if (x[1], x[2]) not in present]
    from_final = [x for x in missing if same(x[3], final)]
    from_others = [x for x in missing if not same(x[3], final)]
    info(f"{len(acks)} acknowledged writes, {len(missing)} missing on the current writer")
    if not readable:
        pass
    elif a.sync == "true":
        check(not missing, f"every acknowledged write is on the current writer ({len(acks)})",
              f"{len(missing)} acknowledged writes are missing, last {[f'{x[1]}:{x[2]}@{x[0] - a.cut:+.2f}s' for x in missing[-5:]]}")
    else:
        check(not from_final, "every write the current writer acknowledged is still there",
              f"{len(from_final)} writes the current writer acknowledged are missing")
        if from_others:
            info(f"async: {len(from_others)} writes the old writer acknowledged were lost, the last {from_others[-1][0] - a.cut:+.2f}s from the fault")

    if a.probe and readable:
        line = next((l.split() for l in open(a.probe, errors="replace") if l.startswith("probe ")), None)
        if not line or len(line) < 5:
            check(False, "", "the fresh connection made during the takeover never reported back")
        else:
            tag, start, end, rc = line[1], float(line[2]), float(line[3]), line[4]
            held = end - start
            landed = (tag, 1) in present
            check(rc == "0" and held <= a.hold_max and landed,
                  f"a fresh connection opened {start - a.cut:.1f}s after the fault was held {held:.1f}s and reached the new writer",
                  f"the fresh connection opened {start - a.cut:.1f}s after the fault failed after {held:.1f}s (exit {rc}, row {'present' if landed else 'missing'})")

    print("\n".join(out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
