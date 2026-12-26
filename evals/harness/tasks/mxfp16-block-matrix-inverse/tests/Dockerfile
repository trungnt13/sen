FROM sen-eval-mxfp16-block-matrix-inverse:environment

COPY . /tests/
WORKDIR /tests
RUN python /app/generate_cases.py cases 5981573 20 -23 0 \
    && sha256sum --strict -c cases.sha256 \
    && chmod 0700 /tests
