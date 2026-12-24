# Transports

The crate runs on Linux only.

A transport moves datagrams for the async part of ScorpioUdp. It knows nothing about the protocol. The trait is
`scorpio_udp::transport::Transport`.

| Transport | For | Datagrams up to |
|---|---|---|
| `udp::UdpTransport` | Ethernet and WiFi | 1472, on an IPv6 socket 1452 |
| `radio::RadioTransport` with `radio::link::SerialLink` | a radio modem on a serial port (rover) | 114 |
| `radio::RadioTransport` with `radio::link::ConverterLink` | a modem on a UART-Ethernet converter (base) | 114 |
| `memory::MemoryNetwork` | tests: seeded loss, repetition, delay and reordering | what is set |

## Rules

- `send` and `recv` take `&self`, so one task can do both. `recv` loses nothing when its future is dropped.
- An error is final. A lost datagram, a missing route or a full queue is not an error.
- Nothing polls. A task is woken by a datagram, or by a timer it set itself. Sockets and ports are watched for reading
  only, so sending wakes nobody.

## What the driver does

- It receives into one `RecvBatch` and uses it again. One wake up can bring many datagrams.
- Build equal sized datagrams into one buffer and hand them over in one `Transmit`, up to `max_segments()`.
- Wait with `writable()` before it asks the core for a packet, and only when there is something to send: on an idle link
  it returns at once. Without it the radio drops what does not fit into `max_queue_time`.
- Call `flush()` before it drops a transport, or the last datagrams on a serial port are thrown away.
- `send` of UDP waits while the send buffer of the system is full, for example on a stalled WiFi. The driver should keep
  receiving and running timers meanwhile.
- Count `datagram_overhead()` when it limits a rate. On the radio a 9 byte acknowledgement takes 15 bytes.
- Drop datagrams that are larger than it allows. Transports deliver them whole.

## UDP

On Linux the socket receives with GRO and `recvmmsg`. It sends each datagram in a call of its own. With
`UdpConfig::segmentation_offload` many datagrams go to the kernel in one call (GSO), which saves CPU time with large
messages, but then the network card may cut them apart, and not every driver does that correctly. The one of the Jetson
AGX Orin (`nvethernet`, kernel 5.15.199-tegra) makes each of them 8 bytes too short and reports no error, and the other
side closes the connection because the packets are damaged. So turn it on only for a network card that was tested. The
bindings for C and C++ never use it.

The socket asks for 4 MiB of receive buffer, because the default of 208 kB
overflows with large messages. The system gives at most `net.core.rmem_max`, so a computer that receives large messages
should set that with `sysctl`. `recv_buffer_size()` tells what it got.

The kernel is told not to cut datagrams into IP fragments. On a path with a smaller MTU than the datagram, for example
some VPNs, such datagrams are lost. `max_datagram` has to fit the path.

## Radio

[radio_modems.md](radio_modems.md) has the settings of the modems and the converter.

The behaviour is the one of `RadioSocket` in scorpio_utils (pull request 28 there, not merged): the same frames
(`COBS(datagram + CRC-32) + 0x00`, checked against 20000 frames of the C++ code), the same check of the modem settings,
and no waiting inside `send`. Differences:

- Sending to another address than the peer, or a datagram that is too large, is counted as dropped. It is not an error,
  because errors are final.
- `writable()` is new.
- Warnings are not logged. The application asks `is_unencrypted()` and `modem_settings()`.

**Nothing here has run on real hardware.** The tests use a simulated modem, a pseudo terminal and UDP sockets on one
computer. Still to do on the devices, next to the [bench test](radio_modems.md#bench-test):

1. `+++` and `ATI5` through the converter and through the UART of the rover.
2. RTS/CTS, which a pseudo terminal does not have.
3. `byte_rate` and `max_queue_time` against the real radio: compare what one side sends with what the other gets.
4. CPU use on a real serial port, where bytes arrive a few at a time.
5. Dropping the transport while the modem holds the port with RTS/CTS: it must not wait 30 s. A pseudo terminal never
   has unsent bytes, so no test covers this.
