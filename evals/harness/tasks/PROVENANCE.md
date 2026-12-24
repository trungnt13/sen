# Harness task provenance

The Harbor package SHA-256 identifies the original downloaded task, not the
modified checkout. Before adapting the tasks, the extracted package files
were verified against the Git blobs at the linked licensed revisions.

| Task | Licensed source revision | Original Harbor package SHA-256 |
| --- | --- | --- |
| [sglang-qwen-burst](sglang-qwen-burst/) | [Terminal-Bench, `6dac399`](https://github.com/harbor-framework/terminal-bench/tree/6dac399a3ebd34efbc675c03eb9f88ccf5dae047/tasks/sglang-qwen-burst) | `405b3837c4b9186e60351db3d376aabd355c5f0a8c60db494ee53ee8a49b7fc8` |
| [vpp-loss-divergence](vpp-loss-divergence/) | [Terminal-Bench, `6dac399`](https://github.com/harbor-framework/terminal-bench/tree/6dac399a3ebd34efbc675c03eb9f88ccf5dae047/tasks/vpp-loss-divergence) | `8d020c581371bffe38aff2c0ff9816d0dd61e35a9baba4cbe1eb14c7e738ce78` |
| [microarch-modeling](microarch-modeling/) | [Terminal-Bench Science v0.1.0, `f81afac`](https://github.com/harbor-framework/terminal-bench-science/tree/f81afac4f11048e77a15dfc8fb1dbfb897fea0ce/tasks/engineering-sciences/electrical-engineering/microarch-modeling) | `356fc64e3430d6322cd1dcefa6c827b8db7719fe9a5a7ef0bd8c0028f6398983` |
| [amr-poisson-optimize](amr-poisson-optimize/) | [Terminal-Bench Science v0.1.0, `f81afac`](https://github.com/harbor-framework/terminal-bench-science/tree/f81afac4f11048e77a15dfc8fb1dbfb897fea0ce/tasks/mathematical-sciences/applied-mathematics/amr-poisson-optimize) | `fd1639a9333784522961ee9efc18bb2b6f0e7f0830e3d131780b036d2848c2e1` |
| [participle-grammar-conflict-analysis](participle-grammar-conflict-analysis/) | [Datacurve DeepSWE, `0b9fabb`](https://github.com/datacurve-ai/deep-swe/tree/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/tasks/participle-grammar-conflict-analysis) | Not a Harbor package; pinned Git revision |
| [csstree-shorthand-expansion-compression](csstree-shorthand-expansion-compression/) | [Datacurve DeepSWE, `0b9fabb`](https://github.com/datacurve-ai/deep-swe/tree/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/tasks/csstree-shorthand-expansion-compression) | Not a Harbor package; pinned Git revision |
| [biped-contact-dynamics](biped-contact-dynamics/) | [Terminal-Bench 4.0, `452bf30`](https://github.com/harbor-framework/terminal-bench/tree/452bf305c6daa62fc59061d22133a7cbc7c1572e/tasks/biped-contact-dynamics) | Fetched by pinned Git revision, not as a package |

## Licenses and notices

- Terminal-Bench: [`LICENSE` at the licensing commit](https://github.com/harbor-framework/terminal-bench/blob/6dac399a3ebd34efbc675c03eb9f88ccf5dae047/LICENSE), Apache-2.0. Task authors: Arpandeep Khatua (SGLang), Chaitanya Dwivedi (VPP) and Qingquan Bao (biped, from [the 4.0 revision](https://github.com/harbor-framework/terminal-bench/blob/452bf305c6daa62fc59061d22133a7cbc7c1572e/LICENSE)). The biped model data keeps its [2DBiped notice](https://github.com/harbor-framework/terminal-bench/blob/452bf305c6daa62fc59061d22133a7cbc7c1572e/tasks/biped-contact-dynamics/environment/data/LICENSE_2DBiped).
- Terminal-Bench Science: [`LICENSE` at v0.1.0](https://github.com/harbor-framework/terminal-bench-science/blob/f81afac4f11048e77a15dfc8fb1dbfb897fea0ce/LICENSE), Apache-2.0, copyright 2026 Harbor Framework Team. Task authors: Chenyu Wang (microarch) and Bo Chen (AMR).
- Datacurve DeepSWE: [`LICENSE` at the pinned revision](https://github.com/datacurve-ai/deep-swe/blob/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/LICENSE), Apache-2.0.
- Starter source: [SGLang `51a9403`](https://github.com/sgl-project/sglang/tree/51a94031042a60c70b38a818e0d26047c1008936) has an [Apache-2.0 license](https://github.com/sgl-project/sglang/blob/51a94031042a60c70b38a818e0d26047c1008936/LICENSE). [Participle `1051d47`](https://github.com/alecthomas/participle/tree/1051d4767b5a469936daf5f1cebb63da6c9fb776) has an [MIT license](https://github.com/alecthomas/participle/blob/1051d4767b5a469936daf5f1cebb63da6c9fb776/COPYING). [CSSTree `88e3d96`](https://github.com/csstree/csstree/tree/88e3d965c0b1628642a30a841745b410d6835052) has an [MIT license](https://github.com/csstree/csstree/blob/88e3d965c0b1628642a30a841745b410d6835052/LICENSE). Retain notices for included source files.
- Microarch's stock ChampSim policy files retain their [Apache-2.0 license with the Derived Hardware Exception](microarch-modeling/environment/data/policies/STOCK_CHAMPSIM_LICENSE). The separately licensed trace outputs and their attribution are described in [the dataset notice](microarch-modeling/NOTICE).

These grants cover the task files and the separately identified starter and
fixture files, not unrelated contents of remote Docker images or SPEC CPU 2017
media. Preserve upstream copyright and canary notices. The original task
packages excluded SGLang's upstream `cheat/` and microarch's upstream
`authoring/`; those directories are not benchmark inputs.

## Local adaptations

The pinned originals linked above are the baseline for reviewing local changes.
All seven tasks adapt `task.toml` and the environment and verifier Dockerfiles
for prepared, isolated runs. Task-specific changes:

- Preparation fetches SGLang and Participle at the commits above and creates
  ignored starter packs. Each task pins a SHA-256 over the Git objects: the
  upstream base commit, its tree and files (including licenses and notices),
  with no ancestor commits. Pack compression may differ between Git versions.
- SGLang and microarch invoke their preinstalled verifier dependencies directly
  in `tests/test.sh`, without dependency resolution during grading.
- VPP runs submitted modules as an unprivileged user with a private output
  directory. The verifier exchanges only a bounded JSON loss trace, restores
  clean packages before reference generation and keeps them for grading.
  It repeats the PyTorch CPU pin during NeMo dependency resolution and uses
  one OpenMP and MKL thread per rank in both images.
- Preparation downloads most unmodified CSSTree and Biped files from the
  pinned revisions. Each task.toml records their hashes. Their licenses are
  linked above, not copied.
- CSSTree uses the upstream prebuilt task image, pinned by digest, for its
  starter checkout.
- Biped pins its base image and locks Python and apt packages. Its upstream
  `cheat/` directory is excluded. The prompt still states the upstream
  28,800-second limit; the runner's deadline applies.
- Microarch downloads the original traces only at preparation time.
  The trace README and microarch task.toml record their hashes.

The repository holds verifier and oracle inputs for reproducibility; agent
environments must not receive those files.
