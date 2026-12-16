from solution import Config

events = []
defaults = {"b": 4, "a": 2}
c = Config(defaults, lambda *a: events.append((*a, c.get("b"))))
c.set("a", 2)
with c.transaction():
    c.set("b", 7)
    try:
        with c.transaction():
            c.set("b", 5)
            c.set("x", True)
    except ValueError:
        pass
    else:
        raise AssertionError("the nested transaction must propagate validation errors")
    assert c.get("b") == 7 and not events
    with c.transaction():
        c.set("a", 8)
        c.set("b", 9)
        c.set("c", 1)
    assert c.get("c") == 1 and not events
assert events == [("a", 2, 8, 9), ("b", 4, 9, 9), ("c", None, 1, 9)]
events.clear()
interrupt = KeyboardInterrupt()
try:
    with c.transaction():
        with c.transaction():
            c.set("x", 4)
        raise interrupt
except KeyboardInterrupt as exc:
    assert exc is interrupt
else:
    raise AssertionError("the outer transaction must propagate the interruption")
defaults["x"] = 88
assert not events and c.get("x") == 88
with c.transaction():
    c.set("b", 2)
    c.set("b", 9)
assert not events
c.set("c", 11)
assert events == [("c", 1, 11, 9)]
