FROM python:3.11-slim@sha256:d53230baf257e695b3d3096b8bfe47bb24ebde171eb74b9d3c5164cf017849cf

RUN apt-get update \
    && apt-get install -y --no-install-recommends gcc g++ libc6-dev util-linux valgrind \
    && rm -rf /var/lib/apt/lists/*
RUN dpkg-query -W > /tmp/packages \
    && echo "cd5915dc5f7b95b6ce7feb0bb74d55896331fa38e6a23c8817ef3a5cf94b138c  /tmp/packages" | sha256sum -c - \
    && rm /tmp/packages

WORKDIR /app
COPY requirements.lock /tmp/requirements.lock
RUN python -m pip install --no-cache-dir -r /tmp/requirements.lock \
    && python -m pip freeze > /tmp/installed \
    && cmp /tmp/requirements.lock /tmp/installed

COPY MODEL_FORMAT.md cost.py generate_cases.py cases.sha256 /app/
RUN python generate_cases.py cases 13173 -23 0 20 \
    && sha256sum --strict -c cases.sha256
