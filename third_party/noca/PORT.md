# NOCA visual controller port

Source revision [NVIDIA/NOCA 0807956d52a0da2664259973ceb5d1e9122dd00f](https://github.com/NVIDIA/NOCA/tree/0807956d52a0da2664259973ceb5d1e9122dd00f/controllers/computer_controller).
The copyright and Apache-2.0 terms are reproduced in [LICENSE](LICENSE) and [NOTICE](NOTICE).
The third-party inventory referenced in NOTICE is in the upstream repository.
This port does not redistribute the Python runtime or its vendor dependencies.

| Original path under controllers/computer_controller | Rust adaptation |
|---|---|
| services/input_controller.py, WindowsSendInputExecutor and _WindowsSendInputBackend | Platform input planning, absolute virtual pixels, buttons, wheel detents, drag interpolation, UTF-16, key sequences and accepted-prefix accounting |
| platforms/windows/native.py and platforms/windows/visual.py | Native window identity, physical display rectangles, clipping, hit testing and foreground checks |
| core/physical_input.py | Per-call held input cleanup using the existing task lease and cancellation signal |

Changes by this project include native Rust types, local stdio transport, expiring task-bound observations, independent allowlists and bounded single-call input sequences.
The [upstream controller](https://github.com/NVIDIA/NOCA/tree/0807956d52a0da2664259973ceb5d1e9122dd00f/controllers/computer_controller) also has its own HTTP transactions, accessibility providers, agent and VM infrastructure. Those are outside this visual adapter.
