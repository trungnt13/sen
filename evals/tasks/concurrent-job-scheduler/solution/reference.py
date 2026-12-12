import asyncio


class Pool:
    def __init__(self):
        self.jobs = {}

    async def run(self, key, factory):
        task = self.jobs.get(key)
        if task is None or task.done():
            task = self.jobs[key] = asyncio.create_task(factory())

            def clear(done):
                if self.jobs.get(key) is done:
                    del self.jobs[key]
                if not done.cancelled():
                    done.exception()

            task.add_done_callback(clear)
        return await asyncio.shield(task)
