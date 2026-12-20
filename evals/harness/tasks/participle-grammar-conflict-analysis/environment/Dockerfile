# Modified for SEN: prepared images and offline execution.
FROM public.ecr.aws/d3j8x8q7/swe-bench-202605@sha256:ca07a0694c51625a3c793742a9eeff4bb45a4ef04baddf446de7e44dcb861d60
WORKDIR /
RUN rm -rf /app
ENV GOPROXY=off GOTOOLCHAIN=local

# SEN: reconstruct just the base tree and commit; no remote or ancestor objects.
WORKDIR /app
COPY starter.pack /tmp/starter.pack
ARG BASE_COMMIT
RUN git init -q -b main && echo "$BASE_COMMIT" > .git/shallow \
    && git index-pack --stdin < /tmp/starter.pack && rm /tmp/starter.pack \
    && git reset --hard "$BASE_COMMIT" && git fsck --full
