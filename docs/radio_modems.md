# Setting up the radio modems

For a pair of RFD868x (EU) or RFD900x (US, AU) modems. The rover has its modem on a serial port. The one of the base
station is behind a USR-TCP232-E2, a converter from serial port to Ethernet. Each side can use either way. How the code
uses them is in [transports.md](transports.md#radio), and `docs/radio.md` in `scorpio_bridge` has all keys of its
config, such as `converter_port` below.

It ran on a pair of real RFD868x modems (firmware SiK 3.57) about 8 m apart, on USB serial ports. **The converter, the
range and RFD900x modems have not been tried yet.** The tests in this repository use simulated modems. Do the [bench
test](#bench-test) before anything depends on this link. Only the rate for the EU at 200 kbit/s is measured, the others
are estimates.

## Settings of the modem

The same on both modems, set with AT commands or the tools of RFD.

| Setting | Value | Why |
|---|---|---|
| `MAVLINK` | 0 | The default 1 regroups the data and adds packets of the modem's own. **Checked at the start**, it fails otherwise |
| `AIR_FRAMELEN` | `air_frame_size`, 120 by default | More only works on hardware with the mark `9X2` on the board. **Checked**, it fails if the modem has less |
| `ENCRYPTION_LEVEL` | not 0, with the same key on both | Off by default. Then anyone with such a modem and our `NETID` can listen and drive the rover |
| `SERIAL_SPEED` | `baud_rate` | The modem shows it in thousands, 57 for 57600. That is the default, which is slower than the radio in the US and AU modes |
| `RTSCTS` | 1 with `hardware_flow_control`, else 0 | |
| `ECC` | 0 to start with | 1 halves the rate, so `byte_rate` has to be halved too |
| `NETID` | our own | Keeps pairs apart. It is no protection |
| `DUTY_CYCLE` | 10 for the EU high power channel, 100 in the US and AU | Required by law in the EU |

`TXPOWER`, `AIR_SPEED` and the frequencies depend on the country and the antenna. They do not matter to the code. In the
EU the modems were tried with `MIN_FREQ=869400`, `MAX_FREQ=869650`, `NUM_CHANNELS=1`, `AIR_SPEED=200` and `TXPOWER=10`
(10 mW). 200 is the fastest `AIR_SPEED` that the manual lists for the EU, but the modems also accept others.

## Settings of the converter

| Setting | Value | Why |
|---|---|---|
| Work mode | UDP client | It sends only to the remote address and accepts packets from nobody else |
| Remote IP and port | the base computer and its `local_port` | The computer needs a fixed IP address |
| Local port | the `converter_port` of the config | Not 0, which means a random one |
| Serial port | UART 0 | Only this one has RTS/CTS |
| Baud rate, 8N1 | `SERIAL_SPEED` of the modem | |
| Similar RFC2217 | off | It changes the baud rate when 8 certain bytes are in the data |
| Heartbeat packet, registration packet | off | They would end up in the radio data |

The converter throws data away when it gets more than about half of what the baud rate allows. So `byte_rate` must stay
below `baud_rate / 20`: 2880 at 57600, 5760 at 115200.

## Choosing the numbers

| | EU, 56 kbit/s | EU, 200 kbit/s | US and AU |
|---|---|---|---|
| `byte_rate` | 500 | 1000 | 4000 at 115200 baud |
| `max_queue_time` | 500 ms | 250 ms | 200 ms |

These are starting points for the range tests. The 1000 is measured: with both sides sending all the time, the round trip
stayed at 0.2 s, or at most 0.32 s with encryption. With 1100 it grew to 0.3 s without encryption, and with 1300 to more
than 1 s after about half a minute, although no packet was lost.

The other two are estimates. A duty cycle of 10% should leave 590 bytes per second in each direction at 56 kbit/s. The
same estimate gave 1450 at 200 kbit/s, which was too much.

- **`byte_rate`** is what this side may send per second on average, framing included. If it is too high, the modem
  collects about 2 KB, which is seconds of old data, and then throws data away. If it is too low, rate is wasted.
- **`max_queue_time`**: a datagram that would leave later than this is dropped. Two full air frames should fit into it,
  otherwise a full packet only leaves when the link is idle.

## Settings of ScorpioUdp

`byte_rate` belongs to the transport: it keeps the queue in front of the modem short. ScorpioUdp also needs its own
limit `max_rate`, a little lower, so that packets wait where an urgent message can still overtake them. Its times have
to fit a slow link as well. Whoever opens the endpoint sets them, no default does. `scorpio_bridge` uses these
(`rust/crates/scorpio_bridge/src/radio.rs` there):

| | |
|---|---|
| `max_rate` | 95% of `byte_rate` |
| `max_ack_delay_ms` | 200 |
| `initial_rtt` | 1 s |
| `open_timeout`, `close_timeout`, `half_open_timeout` | 30 s |
| `idle_timeout_ms` | `radio.timeout_ms` of its config, 5 s by default |

The driver lowers `max_datagram` to what fits into an air frame. For an even slower link, or many streams, section 10 of
the [spec](spec.md#10-limits-and-timers) has longer times.

## Bench test

In this order, because each step relies on the one before:

1. **`+++` through the converter.** The manual of the modem says that this is all it takes to reach its command mode,
   but one of our notes says that it needs RTS/CTS. If the modem does not answer, check this first with a terminal.
2. The same over the UART of the rover.
3. The mark on the boards: only `9X2` can do more than 120 bytes per air frame.
4. What one side sends and the other one receives at the chosen `byte_rate`, next to each other, without and with load,
   with the final `ENCRYPTION_LEVEL`, `AIR_SPEED` and duty cycle.
5. The round trip time.
6. Range.
