# The C and C++ interface

`crates/scorpio_udp_ffi` lets C and C++ programs use the crate. How to build and link it is in `docs/packaging.md`.

| Header | For |
|---|---|
| `scorpio_udp_ffi/scorpio_udp_ffi.h` | C. Every function has its rules next to it |
| `scorpio_udp_ffi/scorpio_udp.hpp` | C++17. Frees by itself, events are a `std::variant`. Only a header, on top of the C one |

## How it is used

An endpoint is a UDP socket with all its connections. It has a thread of its own that sleeps until a datagram, a call or
a timer needs it. No call waits, except the ones that say so, and everything that happens is one queue of events:

```cpp
scorpio_udp::Endpoint endpoint("0.0.0.0:5000");
while (auto event = endpoint.next()) {  // sleeps until something happens
  if (auto * asked = std::get_if<scorpio_udp::StreamAsked>(&*event)) {
    (void)endpoint.accept(asked->connection, asked->stream);  // the peer may have gone meanwhile
  } else if (auto * readable = std::get_if<scorpio_udp::Readable>(&*event)) {
    while (auto message = endpoint.recv(readable->connection, readable->stream)) {
      if (endpoint.send(readable->connection, readable->stream, *message) == scorpio_udp::SendResult::Full) {
        // keep it until the event Writable
      }
    }
  }
}
```

A program with a loop of its own (epoll, asio, a ROS node) watches the descriptor `endpoint.fd()` instead. It is readable
while there may be events. When it is, call `next_for(0ms)` until it gives nothing. If `has_ended()` is true then, stop
watching it, because it stays readable after the end.

## Approaches

| Structure | Good | Bad |
|---|---|---|
| **On `endpoint::start`: numbers for connections and streams, one queue of events** | about 30 small functions, a program can wait for everything at once, nothing can dangle except the endpoint | a program has to have a loop |
| On `socket::Socket`: an object for each connection and stream, calls that wait | short programs with a thread for each stream | waiting for hundreds of streams at once needs a second mechanism |
| Callbacks from the thread of the library | no loop | calls from a foreign thread, deadlocks and callbacks after the end are easy to get wrong |

The second one can be added later next to the first.

## Choices

- **Panics stay inside.** Every function catches them and gives `SUDP_PANIC`. After that the endpoint may be
  half changed, so every later call on it gives `SUDP_PANIC` too. Only `sudp_shutdown` and `sudp_free` still do their
  work. A panic in the thread of the endpoint does the same. `Watched` notices it, because the driver itself reports it
  like an error of the socket. Running out of memory still ends the program, as everywhere in Rust.
- **The thread takes no signals**, so that they reach the threads of the program that wait for them.
- **Waking up is an eventfd**, for `sudp_next_event` as well as for loops of the program. It is written once, when the
  first event comes after the queue was found empty, not for each event.
- **Numbers from C are checked.** Structs have plain integers where Rust has `bool` or `enum`, so that a wrong value is
  `SUDP_INVALID` and not undefined behaviour.
- **A message that arrives is not copied**: `sudp_message` owns the memory of Rust until `sudp_message_free`. One that is
  sent is copied once.
- **What is left of an ended connection belongs to the C++ event.** Messages that arrived can be read as long as the
  `ConnectionEnded` lives, and its destructor releases them. So nothing leaks if a program ignores the event.
- **The header is written by hand** and not generated, because it is the documentation. Tests compare every constant and
  the place of every field with Rust.
- **Only UDP.** The radio needs the settings of a modem and is not offered to C yet.

## Tests

`ros/scorpio_udp_ffi_test` has the useful scenarios of the C++ version, rewritten for this interface: both directions, all
modes, loss, large and empty messages, refusals, full buffers, a silent and a restarted peer, and ends at every moment.
They run over real UDP sockets on this computer, with a small program in between that loses, repeats and delays
datagrams. `scripts/ros-check.sh` runs them with the address sanitizer, which also finds leaks and sees the memory of
Rust, because that comes from `malloc`. If a test stops at once with many lines `DEADLYSIGNAL`, the kernel spreads
addresses too far for the sanitizer of an old gcc: `sudo sysctl vm.mmap_rnd_bits=28` on the computer that runs Docker.

They also passed once with the Rust code itself built for the address and the thread sanitizer. That needs an unstable
option of the compiler, so CI does not repeat it.

Scenarios about bytes of the old packets have no place here. The core has its own tests for its packets.
