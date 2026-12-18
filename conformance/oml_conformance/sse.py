"""A small server-sent events parser (WHATWG HTML, "Server-sent events").

Chat streaming uses `data: {json}` events ending with `data: [DONE]`, and
queue feedback comes as comment lines `: oml-queue {json}`
(spec/04-api.md §4.4).
"""

from __future__ import annotations

from collections.abc import Iterable, Iterator
from dataclasses import dataclass, field


@dataclass
class Event:
    data: str
    event: str = "message"
    id: str | None = None


@dataclass
class Item:
    """Either an event or a comment line, in the order they arrived."""

    event: Event | None = None
    comment: str | None = None


@dataclass
class _Builder:
    data: list[str] = field(default_factory=list)
    event: str = ""
    id: str | None = None


def parse(lines: Iterable[bytes]) -> Iterator[Item]:
    b = _Builder()
    for raw in lines:
        line = raw.decode("utf-8")
        if line == "":
            if b.data:
                yield Item(event=Event(data="\n".join(b.data), event=b.event or "message", id=b.id))
            b = _Builder()
            continue
        if line.startswith(":"):
            yield Item(comment=line[1:].lstrip(" ") if line.startswith(": ") else line[1:])
            continue
        name, sep, value = line.partition(":")
        if sep and value.startswith(" "):
            value = value[1:]
        if name == "data":
            b.data.append(value)
        elif name == "event":
            b.event = value
        elif name == "id":
            b.id = value
        # "retry" and unknown fields are ignored, as the SSE rules say.
    if b.data:
        # A stream that ends without a final blank line: the last event is
        # dropped by SSE parsers. Report it so tests can flag it.
        yield Item(event=Event(data="\n".join(b.data), event="__unterminated__"))
