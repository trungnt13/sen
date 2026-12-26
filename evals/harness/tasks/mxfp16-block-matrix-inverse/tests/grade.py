"""Grade a standalone inverse with Cachegrind and independent FP64 checks."""

import os
import signal
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

os.environ["OPENBLAS_NUM_THREADS"] = "1"
sys.path.insert(0, "/app")

import numpy as np
from cost import PROFILE, SIZES, command, cost, single_report

BUDGET = {256: 7_750_000, 512: 67_400_000, 1024: 539_000_000}


class SubmissionError(Exception):
    """The submission could not be measured normally."""


def read_regular(path, max_size):
    with os.fdopen(
        os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb"
    ) as file:
        info = os.fstat(file.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > max_size:
            raise SubmissionError(f"invalid {path.name}: not regular or too large")
        content = file.read(max_size + 1)
    if len(content) > max_size:
        raise SubmissionError(f"oversized {path.name}")
    return content


def run(argv, cwd, timeout):
    with tempfile.TemporaryFile() as log:
        proc = subprocess.Popen(
            argv,
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=log,
            start_new_session=True,
            env={
                "PATH": os.defpath,
                "LC_ALL": "C",
                "HOME": str(cwd),
                "TMPDIR": str(cwd),
            },
        )
        try:
            status = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            raise SubmissionError(f"command timed out after {timeout}s") from exc
        finally:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait()
        log.seek(0)
        return status, log.read(4096).decode(errors="replace").strip()


def inverse(executable, n, data, root, *, instrumented):
    with tempfile.TemporaryDirectory(dir=root) as folder:
        cwd = Path(folder)
        cwd.chmod(0o1777)
        path = cwd / "input.bin"
        path.write_bytes(data)
        path.chmod(0o444)

        # Use the same Valgrind instruction translation for the paired
        # comparison without adding another cache simulation.
        argv = (
            command(executable, n, cwd / PROFILE)
            if instrumented
            else ["/usr/bin/valgrind", "--tool=none", executable, str(n)]
        )
        status, stderr = run(
            [
                "setpriv",
                "--reuid=nobody",
                "--regid=nogroup",
                "--clear-groups",
                "--no-new-privs",
                "prlimit",
                "--fsize=8388608",
                "--",
                *argv,
            ],
            cwd,
            90,
        )
        if status:
            raise SubmissionError(f"inverse exited {status}: {stderr}")

        try:
            output = read_regular(cwd / "output.bin", 4 * n * n)
        except OSError as exc:
            raise SubmissionError("missing or unreadable output.bin") from exc
        if len(output) != 4 * n * n:
            raise SubmissionError("wrong output.bin length")
        if not instrumented:
            return output, None
        try:
            return output, cost(
                read_regular(single_report(cwd), 8 << 20).decode().splitlines()
            )
        except (OSError, KeyError, ValueError) as exc:
            raise SubmissionError(f"invalid Cachegrind report: {exc}") from exc


def quantized_input_twin(a):
    # For well-conditioned fixtures, a quantized group usually rounds to itself.
    # Retain the original group if rounding changed the absmax's scale exponent
    # enough that repeating the conversion would change any lane's value.
    groups = a.reshape(-1, 32)

    def quantize(x):
        largest = np.max(np.abs(x), axis=1, keepdims=True)
        e = np.maximum(np.frexp(largest)[1] - 16, -127)
        scaled = np.clip(np.ldexp(x, -e), -65504, 65504)
        return np.ldexp(scaled.astype("<f2").astype("<f4"), e)

    canonical = quantize(groups)
    twin = np.where(
        np.all(quantize(canonical) == canonical, axis=1, keepdims=True),
        canonical,
        groups,
    )
    if np.array_equal(groups, twin) or not np.array_equal(quantize(twin), canonical):
        raise RuntimeError("invalid input-quantization twin")
    return twin.astype("<f4").tobytes()


def grade():
    sources = []
    for name in ("inverse.c", "inverse.cpp"):
        path = Path("/logs/artifacts") / name
        try:
            sources.append((name, read_regular(path, 1 << 20)))
        except FileNotFoundError:
            pass
        except OSError as exc:
            raise SubmissionError(f"unreadable {name}") from exc
    if len(sources) != 1:
        raise SubmissionError("submit exactly one of inverse.c and inverse.cpp")

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        root.chmod(0o711)
        build = root / "build"
        build.mkdir()
        build.chmod(0o1777)
        name, content = sources[0]
        source = build / name
        source.write_bytes(content)
        source.chmod(0o444)
        compiler = "gcc" if name.endswith(".c") else "g++"
        status, stderr = run(
            [
                "setpriv",
                "--reuid=nobody",
                "--regid=nogroup",
                "--clear-groups",
                "--no-new-privs",
                compiler,
                "-O3",
                "-march=x86-64-v3",
                source,
                "-lm",
                "-o",
                "inverse",
            ],
            build,
            20,
        )
        if status:
            raise SubmissionError(f"compilation exited {status}: {stderr}")
        candidate = root / "candidate"
        candidate.write_bytes(read_regular(build / "inverse", 8 << 20))
        candidate.chmod(0o555)

        passed = True
        for n in SIZES:
            case = Path("/tests/cases") / str(n)
            data = (case / "input.bin").read_bytes()
            a = np.frombuffer(data, "<f4").reshape(n, n)
            eye = np.eye(n)
            a64 = a.astype(np.float64)

            output, score = inverse(candidate, n, data, root, instrumented=True)
            result = np.frombuffer(output, "<f4").astype(np.float64).reshape(n, n)
            residual = np.linalg.norm(a64 @ result - eye) / n
            limit = 6e-4 / n**0.5
            print(
                f"N={n} residual={residual:.6g} limit={limit:.6g} "
                f"cost={score} budget={BUDGET[n]}",
                flush=True,
            )
            passed &= residual <= limit and score <= BUDGET[n]
            if n == SIZES[0]:
                twin, _ = inverse(
                    candidate, n, quantized_input_twin(a), root, instrumented=False
                )
                same = twin == output
                print(
                    f"N=256 equivalent MXFP16 input: {'same' if same else 'different'} output",
                    flush=True,
                )
                passed &= same
    return passed


if __name__ == "__main__":
    try:
        passed = grade()
    except SubmissionError as exc:
        print(f"Submission failed: {exc}", flush=True)
        passed = False
    Path("/logs/verifier/reward.txt").write_text(f"{int(passed)}\n")
