# Modified for SEN: prepared images and offline execution.
# Verifier image: the pinned task image with the hidden tests baked in.
# tests/ is the build context; the agent never sees this container.
FROM sen-eval-csstree-shorthand-expansion-compression:environment

COPY test.sh /tests/test.sh
COPY test.patch /tests/test.patch
COPY grader.py /tests/grader.py
COPY config.json /tests/config.json
# Upstream runs the submission as root. The patch gives it an unprivileged user.
COPY unprivileged.patch /tests/unprivileged.patch
RUN patch --fuzz=0 /tests/test.sh /tests/unprivileged.patch && chmod +x /tests/test.sh
