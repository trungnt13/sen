import contextlib


class Config:
    def __init__(self, defaults, notify):
        self.defaults = defaults
        self.local = {}
        self.depth = 0
        self.notify = notify

    def get(self, key):
        return self.local.get(key, self.defaults.get(key))

    def set(self, key, value):
        if type(value) is not int or value < 0:
            raise ValueError(key)
        old = self.get(key)
        self.local[key] = value
        if not self.depth and old != value:
            self.notify(key, old, value)

    @contextlib.contextmanager
    def transaction(self):
        before = self.local.copy()
        self.depth += 1
        try:
            yield
        except BaseException:
            self.local = before
            raise
        finally:
            self.depth -= 1
        if not self.depth:
            for key in sorted(self.local):
                old = before.get(key, self.defaults.get(key))
                if old != self.get(key):
                    self.notify(key, old, self.get(key))
