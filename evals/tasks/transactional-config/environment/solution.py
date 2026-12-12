class Config:
    def __init__(self, defaults, notify):
        self.defaults = defaults
        self.local = {}
        self.notify = notify

    def get(self, key):
        return self.local.get(key, self.defaults.get(key))

    def set(self, key, value):
        if type(value) is not int or value < 0:
            raise ValueError(key)
        old = self.get(key)
        self.local[key] = value
        if old != value:
            self.notify(key, old, value)
