# MXFP16 boundary format

MXFP16 is a task-defined combination of an E8M0 shared power-of-two scale and
32 IEEE 754 binary16 elements. It is not a claim that MXFP16 is a standardized
OCP MX element format. Use one scale for each group of 32 contiguous columns
within an individual row (or the equivalent logical grouping in packed tiles).
A group must not straddle rows. The raw input and output file formats remain
float32; no separate scale bytes are stored in the files.

For a finite float32 group x, let m = max(abs(x[i])). Compute the shared scale
exponent e and dequantized values q as follows:

1. Set e = floor(log2(m)) - 15, using -126 in place of floor(log2(m)) when
   m is zero. Clamp e below at -127; exponent above 127 is unsupported.
2. Scale by 2^(-e), saturate to [-65504, 65504], then round each element
   to binary16 (5 exponent bits and 10 stored fraction bits, with subnormals
   enabled). Use round-to-nearest, ties-to-even.
3. Decode by multiplying each binary16 value by 2^e. A zero group stays zero.
   If stored, the E8M0 byte is e + 127 (0 through 254; 255 is reserved).

The clamp before conversion is equivalent here to saturating the rounded
finite values after conversion. For example, a group with absmax 1.5 uses
e = -15, and 1.5 is stored as binary16 value 49152. A group with a single
nonzero 2^-30 uses e = -45 and reconstructs 2^-30 rather than rounding it to
zero. Adjoining groups of the same matrix need not share scales.

These choices follow Microsoft microxcaling's
`quantize_mx_op(..., elem_format="fp16", axes=[-1], block_size=32, round="even")`
with `scale_bits=8`, `shared_exp_method="max"`, `mx_flush_fp32_subnorms=False`,
and `custom_cuda=False` (see `mx/mx_ops.py`, `mx/formats.py`, and
`mx/elemwise_ops.py` in commit `7bc41952de394f5cc5e782baf132e7c7542eb4e4`).
The task uses normal finite exponents well within the float32 range.
Dequantizing in place is allowed: the state entering the next block still
has MXFP16 values. An unscaled cast of all elements to binary16 isn't MXFP16.
