import asyncio


class Pool:
    def __init__(self):
        self.jobs = {}
        self.lock = asyncio.Lock()

    async def run(self, key, factory):
        if key not in self.jobs:
            await asyncio.sleep(0)
            self.jobs[key] = asyncio.create_task(factory())
        async with self.lock:
            try:
                return await self.jobs[key]
            finally:
                self.jobs.pop(key, None)
