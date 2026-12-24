from dataclasses import dataclass


@dataclass(frozen=True)
class Layout:
    name: str
    servers: tuple
    cluster: bool = True

    @property
    def workers(self):
        return sum(s != "witness" for s in self.servers)

    @property
    def witness(self):
        return "witness" in self.servers

    @property
    def voters(self):
        return {1: 1, 2: 1, 3: 3, 4: 3}.get(len(self.servers), 5)

    @property
    def fails_over(self):
        return self.voters > 1 and self.workers > 1


LAYOUTS = {
    layout.name: layout
    for layout in (
        Layout("standalone", ("one",), cluster=False),
        Layout("single", ("one",)),
        Layout("two", ("one", "two")),
        Layout("pair", ("witness", "one", "two")),
        Layout("pair-late", ("one", "two", "witness")),
        Layout("three", ("one", "two", "three")),
        Layout("three-witness", ("one", "two", "three", "witness")),
        Layout("five", ("one", "two", "three", "four", "five")),
    )
}
