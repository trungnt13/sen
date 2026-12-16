import asyncio
from bisect import bisect_left
from contextlib import contextmanager


class ConflictError(RuntimeError):
    pass


def caller():
    try:
        return asyncio.current_task()
    except RuntimeError:
        return None


class Config:
    def __init__(self, defaults, notify):
        self.defaults = defaults
        self.local = {}
        self.notify = notify
        self.frames = {}
        # In entry order: first overwritten values between adjacent live snapshots.
        self.history = {}
        self.keys = None

    def _changes(self, owner):
        for task in reversed(self.history):
            yield self.history[task]
            if task is owner:
                return

    def _value(self, owner, key):
        value = self.local.get(key)
        if owner in self.frames:
            for changes in self._changes(owner):
                value = changes.get(key, value)
            value = self.frames[owner][1].get(key, value)
        return value

    def get(self, key):
        owner = caller()
        if owner in self.frames:
            self.frames[owner][0].add(key)
        value = self._value(owner, key)
        return self.defaults.get(key) if value is None else value

    def page(self, lo, hi, limit):
        owner = caller()
        frame = self.frames.get(owner)
        if self.keys is None:
            self.keys = sorted(set(self.local).union(*self.history.values()))
        keys = self.keys
        if frame and frame[1]:
            keys = sorted(set(keys).union(frame[1]))
        page = []
        for i in range(bisect_left(keys, lo), bisect_left(keys, hi)):
            key = keys[i]
            value = self._value(owner, key)
            if value is not None:
                page.append((key, value))
                if len(page) == limit:
                    # The immediate successor of a finite Python string.
                    hi = key + "\0"
                    break
        if frame:
            frame[2].append((lo, hi))
        return page

    def set(self, key, value):
        if type(value) is not int or value < 0:
            raise ValueError(key)
        self._write(key, value)

    def unset(self, key):
        self._write(key, None)

    def _write(self, key, value):
        frame = self.frames.get(caller())
        if frame is None:
            self._publish({key: value})
        else:
            frame[1][key] = value

    def _publish(self, writes):
        events = []
        for key in sorted(writes):
            value = writes[key]
            if self.local.get(key) == value:
                continue
            if value is None or key not in self.local:
                self.keys = None
            if self.history:
                latest = next(reversed(self.history.values()))
                latest.setdefault(key, self.local.get(key))
            old = self.get(key)
            if value is None:
                del self.local[key]
            else:
                self.local[key] = value
            new = self.get(key)
            if old != new:
                events.append((key, old, new))
        for event in events:
            self.notify(*event)

    @contextmanager
    def transaction(self):
        owner = caller()
        parent = self.frames.get(owner)
        if parent is not None:
            self.frames[owner] = tuple(part.copy() for part in parent)
            try:
                yield
            except BaseException:
                self.frames[owner] = parent
                raise
            return

        self.history[owner] = {}
        self.frames[owner] = set(), {}, []
        try:
            yield
            reads, writes, pages = self.frames[owner]
            touched = reads | writes.keys()
            if any(not touched.isdisjoint(d) for d in self._changes(owner)):
                raise ConflictError
            if pages:
                changed = sorted(k for d in self._changes(owner) for k in d)
                for lo, hi in pages:
                    if bisect_left(changed, lo) < bisect_left(changed, hi):
                        raise ConflictError
        finally:
            del self.frames[owner]
            previous = None
            for task, changes in self.history.items():
                if task is owner:
                    break
                previous = changes
            if previous is not None:
                for key, old in self.history[owner].items():
                    previous.setdefault(key, old)
            del self.history[owner]
            if not self.history:
                self.keys = None
        self._publish(writes)
