# Models of the protocol

Before the protocol was written in Rust, its rules were written as small programs that try everything that can happen.
The network of the first three may lose, repeat and reorder every packet at will. They answer the question "are the
rules right?". That the code follows the rules is a different question, which the proofs and `handshake_states.rs` and
`stream_states.rs` of the core answer.

They are only needed when somebody changes these rules. Each one starts with a comment that says what it checks. They
need Python 3 or a C++ compiler and nothing else.

| Program | Rules | Run | Result |
|---|---|---|---|
| `handshake_model.py` | 5.2, two sides, each may accept, dial or both | without options, 1 s | 696 states, no violation |
| | The same, one side restarts once | `--crash` | 85,780 states, no violation |
| `stream_lifecycle_model.py` | 6.1 and 6.4, one stream number, two sides | `1 2` (one open per side, two QoS values), 6 s | 38,639 states, no violation |
| | Five opens per side, random | `5 2 --walk=1,60` (seed, seconds) | About a million steps a minute, no violation in 6.4 million |
| `stream_lifecycle_full_search.cpp` | The same rules | `2 26` (two opens per side, 1 GB of memory) | 955,685 states, no violation |
| `scheduler_model.py` | Priority and rate limit of section 8, slow and fast links | without options, 13 s | 460 random runs, no violation. With all levels busy: HIGH 80%, NORMAL 10%, LOW 10% |

`stream_lifecycle_model.py` without options searches two opens per side and takes very long, the C++ program does the
same in less time.

## Every rule is needed

With an option `--broken-X` a program leaves out one rule. It then has to find a violation, and prints the steps that
lead to it. This shows two things: that the rule is necessary, and that the model would notice a mistake.

| Program | X |
|---|---|
| `handshake_model.py` | `attach`: connect() ignores a known connection. `adopt`: a pending connect() ignores an accepted one. `reject`: REJECT ends the attempt. `retry`: a side that waits never sends INIT again, only seen together with `--crash`. `drop` finds nothing: that rule only saves memory |
| `stream_lifecycle_model.py` | `waitack` is rule R1, `openack` R2, `early` R3, `reply` R4, `done` leaves out DONE. `reply` needs several opens: `3 2 --walk=1,60 --broken-reply`, the others are found with `1 2` |
| `scheduler_model.py` | `share`: no guaranteed share. `reserve`: a level that is due may not use the reserve |

Not in the models: windows, acknowledgement ranges, timers, epochs that start again at 0, and the closing of a
connection.
