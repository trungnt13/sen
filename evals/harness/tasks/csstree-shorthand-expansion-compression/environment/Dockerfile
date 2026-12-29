# Modified for SEN: prepared images and offline execution.
FROM public.ecr.aws/d3j8x8q7/swe-bench-202605@sha256:df2cc59d679c908f8f13f68fc59231a5d6f0c2bcec4b7b26fdf9489eb824a8b2
# The task grades committed work only. A commit must not fail for a missing identity.
RUN git config --system user.name "Agent" && git config --system user.email "agent@localhost"
