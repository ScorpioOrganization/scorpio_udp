# Documentation

New here? Read in this order:

1. [introduction.md](introduction.md): what ScorpioUdp is for, its concepts, and a whole conversation byte by byte.
2. [parts.md](parts.md): how the code is divided and who owns what.
3. [design.md](design.md): why it is built this way, and what the proofs say and do not say.

| To look something up | |
|---|---|
| [spec.md](spec.md) | The protocol: every packet, state, rule, limit and timer. **The reference** |
| [driver.md](driver.md) | The async part and its API, stress tests, fuzzing, CPU measurements |
| [transports.md](transports.md) | UDP, radio modem and the network for tests |
| [radio_modems.md](radio_modems.md) | Settings of the radio modems, and the first test with them |
| [bindings.md](bindings.md) | The C and C++ interface |
| [packaging.md](packaging.md) | Building with ROS 2, crates without network |
| [coverage.md](coverage.md) | The report about tests and proofs |
| [maintaining.md](maintaining.md) | How to change something: checks, tools, a change of the protocol |

| Background | |
|---|---|
| [history.md](history.md) | What was wrong with the C++ version, decisions and their reasons, open work |
| [models/](models/README.md) | Small programs that searched the rules of the protocol for mistakes |
| [plans/](plans) | The plans of the first days. They are not kept up to date |

The rules of every function are next to it in the code. `cargo doc --open --no-deps` shows them as pages.
