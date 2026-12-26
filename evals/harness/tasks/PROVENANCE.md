# Harness task provenance

All tasks use the Harbor task format. The links pin the original version of each
external task. Use them to compare our copy with the original.

| Task | Original | License and authors | SEN changes |
| --- | --- | --- | --- |
| [sglang-qwen-burst](sglang-qwen-burst/) | [Terminal-Bench `6dac399`][tb-sglang] | [Apache-2.0][tb-license], Arpandeep Khatua. Starter: [SGLang][sglang], [Apache-2.0][sglang-license] | Starter fetched at preparation. Verifier dependencies preinstalled |
| [vpp-loss-divergence](vpp-loss-divergence/) | [Terminal-Bench `6dac399`][tb-vpp] | [Apache-2.0][tb-license], Chaitanya Dwivedi | See below |
| [microarch-modeling](microarch-modeling/) | [Terminal-Bench Science v0.1.0][tbs-microarch] | [Apache-2.0][tbs-license], Chenyu Wang. [ChampSim policies](microarch-modeling/environment/data/policies/STOCK_CHAMPSIM_LICENSE) and [traces](microarch-modeling/NOTICE) have their own terms | Traces fetched at preparation. Verifier dependencies preinstalled |
| [amr-poisson-optimize](amr-poisson-optimize/) | [Terminal-Bench Science v0.1.0][tbs-amr] | [Apache-2.0][tbs-license], Bo Chen | Common changes only |
| [participle-grammar-conflict-analysis](participle-grammar-conflict-analysis/) | [DeepSWE `0b9fabb`][ds-participle] | [Apache-2.0][ds-license], Datacurve. Starter: [Participle][participle], [MIT][participle-license] | Starter fetched at preparation |
| [csstree-shorthand-expansion-compression](csstree-shorthand-expansion-compression/) | [DeepSWE `0b9fabb`][ds-csstree] | [Apache-2.0][ds-license], Datacurve. Starter: [CSSTree][csstree], [MIT][csstree-license] | Most files fetched at preparation. Starter from the upstream image, pinned by digest |
| [biped-contact-dynamics](biped-contact-dynamics/) | [Terminal-Bench 4.0 `452bf30`][tb4-biped] | [Apache-2.0][tb4-license], Qingquan Bao. [2DBiped model notice][biped-notice] | Most files fetched at preparation. Python and apt packages locked |
| [mxfp16-block-matrix-inverse](mxfp16-block-matrix-inverse/) | SEN-authored | [Apache-2.0][sen-license]. [Microsoft microxcaling][microxcaling] is a format reference; no code or weights are bundled from it | Deterministic generated fixtures, AVX2/FMA oracle and offline Cachegrind grader |

## Changes

- **Common:** `task.toml` and the environment and verifier Dockerfiles are adapted
  for prepared images and offline runs. The runner's deadline replaces the limit
  in the prompt.
- **Starter packs:** SGLang and Participle contain only the base commit, with no
  history. `task.toml` pins a SHA-256 over the Git objects, because pack
  compression can differ between Git versions.
- **VPP:** submitted modules run as an unprivileged user with a private output
  directory. The verifier exchanges only a bounded JSON loss trace, restores
  clean packages before reference generation and keeps them for grading. The
  PyTorch CPU pin is repeated during NeMo dependency resolution. Both images use
  one OpenMP and MKL thread per rank.
- **Excluded:** upstream `cheat/` (SGLang, Biped) and `authoring/` (microarch).

Keep upstream copyright and canary notices. These licenses do not cover other
contents of remote Docker images or SPEC CPU 2017 media. Agent environments must
not receive the verifier and oracle files stored here.

[tb-sglang]: https://github.com/harbor-framework/terminal-bench/tree/6dac399a3ebd34efbc675c03eb9f88ccf5dae047/tasks/sglang-qwen-burst
[tb-vpp]: https://github.com/harbor-framework/terminal-bench/tree/6dac399a3ebd34efbc675c03eb9f88ccf5dae047/tasks/vpp-loss-divergence
[tb-license]: https://github.com/harbor-framework/terminal-bench/blob/6dac399a3ebd34efbc675c03eb9f88ccf5dae047/LICENSE
[tbs-microarch]: https://github.com/harbor-framework/terminal-bench-science/tree/f81afac4f11048e77a15dfc8fb1dbfb897fea0ce/tasks/engineering-sciences/electrical-engineering/microarch-modeling
[tbs-amr]: https://github.com/harbor-framework/terminal-bench-science/tree/f81afac4f11048e77a15dfc8fb1dbfb897fea0ce/tasks/mathematical-sciences/applied-mathematics/amr-poisson-optimize
[tbs-license]: https://github.com/harbor-framework/terminal-bench-science/blob/f81afac4f11048e77a15dfc8fb1dbfb897fea0ce/LICENSE
[ds-participle]: https://github.com/datacurve-ai/deep-swe/tree/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/tasks/participle-grammar-conflict-analysis
[ds-csstree]: https://github.com/datacurve-ai/deep-swe/tree/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/tasks/csstree-shorthand-expansion-compression
[ds-license]: https://github.com/datacurve-ai/deep-swe/blob/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/LICENSE
[tb4-biped]: https://github.com/harbor-framework/terminal-bench/tree/452bf305c6daa62fc59061d22133a7cbc7c1572e/tasks/biped-contact-dynamics
[tb4-license]: https://github.com/harbor-framework/terminal-bench/blob/452bf305c6daa62fc59061d22133a7cbc7c1572e/LICENSE
[biped-notice]: https://github.com/harbor-framework/terminal-bench/blob/452bf305c6daa62fc59061d22133a7cbc7c1572e/tasks/biped-contact-dynamics/environment/data/LICENSE_2DBiped
[sglang]: https://github.com/sgl-project/sglang/tree/51a94031042a60c70b38a818e0d26047c1008936
[sglang-license]: https://github.com/sgl-project/sglang/blob/51a94031042a60c70b38a818e0d26047c1008936/LICENSE
[participle]: https://github.com/alecthomas/participle/tree/1051d4767b5a469936daf5f1cebb63da6c9fb776
[participle-license]: https://github.com/alecthomas/participle/blob/1051d4767b5a469936daf5f1cebb63da6c9fb776/COPYING
[csstree]: https://github.com/csstree/csstree/tree/88e3d965c0b1628642a30a841745b410d6835052
[csstree-license]: https://github.com/csstree/csstree/blob/88e3d965c0b1628642a30a841745b410d6835052/LICENSE
[sen-license]: ../../../LICENSE
[microxcaling]: https://github.com/microsoft/microxcaling/tree/7bc41952de394f5cc5e782baf132e7c7542eb4e4
