/*
 * ScorpioUdp for C++17: messages over UDP, in streams with different delivery modes. A thin layer on scorpio_udp_ffi.h,
 * whose comments explain the events, settings and results in more detail.
 *
 *   scorpio_udp::Endpoint endpoint("0.0.0.0:5000");
 *   while (auto event = endpoint.next()) {
 *     if (auto * asked = std::get_if<scorpio_udp::StreamAsked>(&*event)) { ... }
 *   }
 *
 * Everything frees itself. Every method of Endpoint can be called from any thread, also at the same time as others. Only
 * its destructor and moves must not overlap with them: call shutdown() and join the other threads first.
 *
 * Exceptions: std::invalid_argument for a wrong argument or an Endpoint that was moved away, std::runtime_error if the
 * socket cannot be opened, Panic for a bug in the library. What can go wrong in a right program is a result.
 */
#ifndef SCORPIO_UDP_FFI__SCORPIO_UDP_HPP_
#define SCORPIO_UDP_FFI__SCORPIO_UDP_HPP_

#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <iterator>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <type_traits>
#include <utility>
#include <variant>

#include "scorpio_udp_ffi/scorpio_udp_ffi.h"

namespace scorpio_udp {

/* A bug in the library. The endpoint is broken and can only be destroyed. */
class Panic : public std::logic_error {
public:
  Panic() : std::logic_error("scorpio_udp: a bug in the library, see the output of the program") { }
};

/* ---- Numbers with a type ---- */

/* Names a connection of one endpoint. Never used again. */
enum class ConnectionId : uint64_t { };

/* How the messages of a stream are delivered. */
enum class Qos : sudp_qos {
  Unreliable = SUDP_UNRELIABLE,
  LatestOnly = SUDP_LATEST_ONLY,
  ReliableUnordered = SUDP_RELIABLE_UNORDERED,
  ReliableOrdered = SUDP_RELIABLE_ORDERED,
  ReliableLatestOnly = SUDP_RELIABLE_LATEST_ONLY
};

/* Which streams send first. */
enum class Level : sudp_level { High = SUDP_LEVEL_HIGH, Normal = SUDP_LEVEL_NORMAL, Low = SUDP_LEVEL_LOW };

/* Why the peer said no or ended something. */
enum class Reason : sudp_reason {
  Closed = SUDP_REASON_CLOSED,
  NotAccepting = SUDP_REASON_NOT_ACCEPTING,
  Busy = SUDP_REASON_BUSY,
  QosMismatch = SUDP_REASON_QOS_MISMATCH,
  Timeout = SUDP_REASON_TIMEOUT,
  Replaced = SUDP_REASON_REPLACED,
  ProtocolError = SUDP_REASON_PROTOCOL_ERROR,
  Reset = SUDP_REASON_RESET,
  Refused = SUDP_REASON_REFUSED
};

/* Why a connection ended. */
enum class Cause : sudp_cause {
  Closed = SUDP_CAUSE_CLOSED,
  ClosedByPeer = SUDP_CAUSE_CLOSED_BY_PEER,
  IdleTimeout = SUDP_CAUSE_IDLE_TIMEOUT,
  PeerRestarted = SUDP_CAUSE_PEER_RESTARTED,
  Replaced = SUDP_CAUSE_REPLACED,
  ProtocolError = SUDP_CAUSE_PROTOCOL_ERROR,
  SocketError = SUDP_CAUSE_SOCKET_ERROR
};

/* Why a stream ended or was not opened. */
enum class End : sudp_end {
  Closed = SUDP_END_CLOSED,
  Refused = SUDP_END_REFUSED,
  PeerReset = SUDP_END_PEER_RESET,
  Reset = SUDP_END_RESET,
  QosMismatch = SUDP_END_QOS_MISMATCH,
  Timeout = SUDP_END_TIMEOUT,
  ProtocolError = SUDP_END_PROTOCOL_ERROR,
  Connection = SUDP_END_CONNECTION
};

/* What became of a message. */
enum class SendResult : sudp_status {
  /* It is queued. */
  Ok = SUDP_OK,
  /* No room now. Writable comes when it is worth to try again. */
  Full = SUDP_FULL,
  /* It can never be sent, it has more fragments than the window of the peer. */
  TooLarge = SUDP_TOO_LARGE,
  /* The stream is not open, not yet or not any more. */
  Closed = SUDP_CLOSED
};

/* What became of Endpoint::open or accept. */
enum class OpenResult : sudp_status {
  Ok = SUDP_OK,
  /* There is no such connection, or it closes. */
  NotConnected = SUDP_NOT_CONNECTED,
  /* open: the number is in use. */
  NumberBusy = SUDP_NUMBER_BUSY,
  /* accept: the peer does not ask for this stream, or not any more. */
  NothingWaits = SUDP_NOTHING_WAITS
};

/* ---- Values ---- */

/* An IP address with a port. */
class Address {
public:
  /* 0.0.0.0:0 */
  Address() { _address.version = 4; }

  explicit Address(const sudp_address & address) : _address(address) { }

  /* From "192.168.1.2:5000" or "[::1]:5000", no names. Not explicit, so that a text can stand for an address. */
  Address(const char * text) {  // NOLINT(runtime/explicit)
    if (sudp_address_parse(text, &_address) != SUDP_OK) {
      throw std::invalid_argument("scorpio_udp: not an address with a port: " + std::string(text ? text : "null"));
    }
  }

  Address(const std::string & text) : Address(text.c_str()) { }  // NOLINT(runtime/explicit)

  uint16_t port() const noexcept { return _address.port; }

  std::string to_string() const {
    std::array<char, SUDP_ADDRESS_TEXT> text{ };
    if (sudp_address_format(&_address, text.data(), text.size()) != SUDP_OK) {
      throw std::invalid_argument("scorpio_udp: not an address");
    }
    return text.data();
  }

  const sudp_address & raw() const noexcept { return _address; }

  friend bool operator==(const Address & a, const Address & b) noexcept {
    return a._address.version == b._address.version && a._address.port == b._address.port &&
           a._address.scope_id == b._address.scope_id &&
           std::memcmp(a._address.ip, b._address.ip, a._address.version == 4 ? 4 : 16) == 0;
  }

  friend bool operator!=(const Address & a, const Address & b) noexcept { return !(a == b); }

private:
  sudp_address _address{ };
};

/* Settings of an endpoint, with the default values. */
struct Config : sudp_config {
  Config() : sudp_config() { sudp_config_init(this); }
};

/* Settings of a stream, with the default values. `level` takes SUDP_LEVEL_HIGH and so on. */
struct StreamConfig : sudp_stream_config {
  StreamConfig() : sudp_stream_config() { sudp_stream_config_init(this); }
};

/* A message that arrived. It owns its bytes, also after the end of the endpoint. */
class Message {
public:
  /* Takes over what sudp_recv gave. */
  explicit Message(sudp_message message) noexcept : _message(message) { }

  Message(Message && other) noexcept : _message(std::exchange(other._message, sudp_message{ })) { }

  Message & operator=(Message && other) noexcept {
    Message taken(std::move(other));
    std::swap(_message, taken._message);
    return *this;
  }

  ~Message() { sudp_message_free(&_message); }

  const uint8_t * data() const noexcept { return _message.data; }
  size_t size() const noexcept { return _message.size; }
  bool empty() const noexcept { return size() == 0; }
  const uint8_t * begin() const noexcept { return data(); }
  const uint8_t * end() const noexcept { return data() + size(); }

private:
  sudp_message _message;
};

namespace detail {
/* What an Endpoint and its events share. */
struct Handle {
  explicit Handle(sudp_endpoint * endpoint) noexcept : raw(endpoint) { }
  Handle(const Handle &) = delete;
  Handle & operator=(const Handle &) = delete;
  ~Handle() { sudp_free(raw); }

  sudp_endpoint * raw;
  std::atomic<bool> ended{ false };
};

inline sudp_status check(sudp_status status) {
  switch (status) {
    case SUDP_INVALID:
      throw std::invalid_argument("scorpio_udp: wrong argument, or an Endpoint that was moved away");
    case SUDP_PANIC:
      throw Panic();
    default:
      return status;
  }
}
}  // namespace detail

/* ---- Events ---- */

/* A connection is there. It lives until ConnectionEnded. */
struct Connected {
  ConnectionId connection;
  Address address;
  /* It is the answer to connect(). */
  bool awaited;
};

/* connect() gave up. */
struct ConnectFailed {
  Address address;
  /* Nothing if the peer did not answer. */
  std::optional<Reason> reason;
};

/* What an ended connection still holds. */
class Remains {
public:
  Remains(std::shared_ptr<detail::Handle> endpoint, ConnectionId connection) noexcept
  : _endpoint(std::move(endpoint)), _connection(connection) { }

  Remains(Remains &&) noexcept = default;

  Remains & operator=(Remains && other) noexcept {
    Remains taken(std::move(other));
    std::swap(_endpoint, taken._endpoint);
    std::swap(_connection, taken._connection);
    return *this;
  }

  ~Remains() {
    if (_endpoint) {
      sudp_release(_endpoint->raw, static_cast<uint64_t>(_connection));
    }
  }

private:
  std::shared_ptr<detail::Handle> _endpoint;
  ConnectionId _connection;
};

/* The connection ended. Before this, each stream that was opened or accepted gave StreamEnded. Messages that arrived can
 * be read with recv() as long as this event lives. Keep or move it for that. Its destructor lets go of them, see
 * sudp_release. */
struct ConnectionEnded {
  ConnectionId connection;
  Cause cause;
  /* With Cause::ClosedByPeer. */
  std::optional<Reason> reason;
  Remains remains;
};

/* The peer wants to open a stream. Answer with accept() or refuse(). */
struct StreamAsked {
  ConnectionId connection;
  uint16_t stream;
  Qos qos;
};

/* The peer does not want it any more. */
struct StreamWithdrawn {
  ConnectionId connection;
  uint16_t stream;
};

/* The answer to open(). Not after accept(), which opens the stream at once. */
struct StreamOpened {
  ConnectionId connection;
  uint16_t stream;
};

/* The peer closes the stream, so send() takes no more. */
struct StreamPeerCloses {
  ConnectionId connection;
  uint16_t stream;
};

/* There are messages. This comes again only after recv() gave nothing. */
struct Readable {
  ConnectionId connection;
  uint16_t stream;
};

/* After SendResult::Full, once: there is room again. */
struct Writable {
  ConnectionId connection;
  uint16_t stream;
};

/* The stream is over or was not opened. What arrived can be read until the number is opened again. */
struct StreamEnded {
  ConnectionId connection;
  uint16_t stream;
  End end;
  /* With End::Refused and End::PeerReset, and with Cause::ClosedByPeer. */
  std::optional<Reason> reason;
  /* With End::Connection. */
  std::optional<Cause> cause;
  /* How many own messages the program of the peer may not have. It can be too high, never too low. */
  uint64_t unconfirmed;
};

using Event = std::variant<
  Connected, ConnectFailed, ConnectionEnded, StreamAsked, StreamWithdrawn, StreamOpened, StreamPeerCloses, Readable,
  Writable, StreamEnded>;

/* ---- Endpoint ---- */

/* A UDP socket with all its connections, and the thread that serves them. */
class Endpoint {
public:
  /* Opens a socket. Port 0 lets the system choose, see address(). */
  explicit Endpoint(const Address & address, const Config & config = Config()) {
    std::array<char, 256> error{ };
    sudp_endpoint * endpoint = nullptr;
    const auto status = sudp_start_udp(&address.raw(), &config, &endpoint, error.data(), error.size());
    switch (status) {
      case SUDP_OK:
        break;
      case SUDP_INVALID:
        throw std::invalid_argument(std::string("scorpio_udp: ") + error.data());
      case SUDP_PANIC:
        throw Panic();
      default:
        throw std::runtime_error("scorpio_udp: cannot open " + address.to_string() + ": " + error.data());
    }
    // Owned by something at every moment, also if there is no memory for the next step.
    std::unique_ptr<sudp_endpoint, decltype(&sudp_free)> owner(endpoint, &sudp_free);
    _handle = std::make_shared<detail::Handle>(endpoint);
    owner.release();
  }

  Endpoint(Endpoint &&) noexcept = default;

  /* Ends the endpoint that was here. */
  Endpoint & operator=(Endpoint && other) noexcept {
    Endpoint taken(std::move(other));
    std::swap(_handle, taken._handle);
    return *this;
  }

  /* Ends every connection at once, see shutdown(). */
  ~Endpoint() {
    // Not left to the handle, because an event can keep it for longer.
    sudp_shutdown(raw());
  }

  /* Ends every connection at once, tells the peers, and closes the socket. Waits for that, at most about a second. Then
   * next() gives the events that are left and after them nothing, also to threads that wait in it. To deliver what is
   * queued, call close() first and wait for ConnectionEnded. */
  void shutdown() { detail::check(sudp_shutdown(raw())); }

  /* Sleeps until something happens. Nothing after the end of the endpoint, by shutdown() or an error of the socket. */
  std::optional<Event> next() { return next_event(-1); }

  /* The same for at most `timeout`. 0 does not wait. If nothing came, has_ended() tells why. */
  template<typename Rep, typename Period>
  std::optional<Event> next_for(std::chrono::duration<Rep, Period> timeout) {
    // As a floating point number, because std::chrono::hours::max() in milliseconds overflows.
    const std::chrono::duration<double, std::milli> milliseconds(timeout);
    if (!(milliseconds.count() > 0)) {
      return next_event(0);
    }
    return next_event(milliseconds.count() < INT32_MAX ? static_cast<int32_t>(std::ceil(milliseconds.count())) : INT32_MAX);
  }

  /* next() or next_for() found out that nothing can happen any more. */
  bool has_ended() const noexcept { return _handle && _handle->ended.load(); }

  /* A descriptor for poll, epoll and the like: readable while there may be events. When it is, call next_for(0ms) until
   * it gives nothing. Then ask has_ended(): after the end it stays readable, so stop watching it. Do not read from it or
   * close it. */
  int fd() const noexcept { return sudp_event_fd(raw()); }

  /* The address of the socket. */
  Address address() const {
    sudp_address address{ };
    detail::check(sudp_local_address(raw(), &address));
    return Address(address);
  }

  /* Why the socket failed. Nothing if it did not. */
  std::optional<std::string> error() const {
    std::array<char, 256> text{ };
    if (detail::check(sudp_error(raw(), text.data(), text.size())) == SUDP_EMPTY) {
      return std::nullopt;
    }
    return text.data();
  }

  /* Connections that take memory: those that live, those that just ended, and those whose ConnectionEnded lives. */
  size_t connection_count() const {
    size_t count = 0;
    detail::check(sudp_connection_count(raw(), &count));
    return count;
  }

  /* Datagrams that made no sense and were dropped. */
  uint64_t dropped_datagrams() const {
    uint64_t count = 0;
    detail::check(sudp_dropped_datagrams(raw(), &count));
    return count;
  }

  /* Round trip time, packets and bytes of a connection since it began. The struct is explained in the C header. Nothing
   * if there is no such connection. */
  std::optional<sudp_statistics> statistics(ConnectionId connection) const {
    sudp_statistics statistics{ };
    if (detail::check(sudp_connection_statistics(raw(), number(connection), &statistics)) != SUDP_OK) {
      return std::nullopt;
    }
    return statistics;
  }

  /* Wants a connection. The answer is Connected, also when there is one already, or ConnectFailed after the
   * connect_timeout_us of the settings, also if the peer said no before. */
  void connect(const Address & address) { detail::check(sudp_connect(raw(), &address.raw())); }

  /* The result of connect() is not wanted any more. A connection that stands already stays. */
  void cancel(const Address & address) { detail::check(sudp_cancel(raw(), &address.raw())); }

  /* Accepts no new messages or streams, delivers what is queued in both directions, and ends the connection. Messages
   * that arrive still have to be read. */
  void close(ConnectionId connection) { detail::check(sudp_close(raw(), number(connection))); }

  /* Ends the connection at once. */
  void abort(ConnectionId connection) { detail::check(sudp_abort(raw(), number(connection))); }

  /* Opens a stream, or joins the peer if it asked for the same number and mode. After OpenResult::Ok the answer is
   * StreamOpened or StreamEnded. */
  [[nodiscard]] OpenResult open(
    ConnectionId connection, uint16_t stream, Qos qos, const StreamConfig & config = StreamConfig()) {
    return static_cast<OpenResult>(
      detail::check(sudp_open(raw(), number(connection), stream, static_cast<sudp_qos>(qos), &config)));
  }

  /* Accepts the stream that the peer asked for. It is open at once. */
  [[nodiscard]] OpenResult accept(
    ConnectionId connection, uint16_t stream, const StreamConfig & config = StreamConfig()) {
    return static_cast<OpenResult>(detail::check(sudp_accept(raw(), number(connection), stream, &config)));
  }

  /* Turns down the stream that the peer asked for. */
  void refuse(ConnectionId connection, uint16_t stream) {
    detail::check(sudp_refuse(raw(), number(connection), stream));
  }

  /* Queues a copy of a message. */
  [[nodiscard]] SendResult send(ConnectionId connection, uint16_t stream, const void * data, size_t size) {
    return static_cast<SendResult>(
      detail::check(sudp_send(raw(), number(connection), stream, static_cast<const uint8_t *>(data), size)));
  }

  /* The same for a text. The 0 at the end of a literal is not sent. */
  [[nodiscard]] SendResult send(ConnectionId connection, uint16_t stream, std::string_view text) {
    return send(connection, stream, text.data(), text.size());
  }

  /* The same for a vector, array, Message or another class with data() and size(). */
  template<
    typename Bytes, typename = std::enable_if_t<
      std::is_class_v<Bytes> &&
      std::is_trivially_copyable_v<std::remove_pointer_t<decltype(std::data(std::declval<const Bytes &>()))>>>>
  [[nodiscard]] SendResult send(ConnectionId connection, uint16_t stream, const Bytes & bytes) {
    return send(connection, stream, std::data(bytes), std::size(bytes) * sizeof(*std::data(bytes)));
  }

  /* The next message if there is one. What nobody reads slows the sender down. */
  std::optional<Message> recv(ConnectionId connection, uint16_t stream) {
    sudp_message message{ };
    if (detail::check(sudp_recv(raw(), number(connection), stream, &message)) == SUDP_EMPTY) {
      return std::nullopt;
    }
    return Message(message);
  }

  /* Accepts no new messages on the stream. It ends when everything arrived in both directions. */
  void close_stream(ConnectionId connection, uint16_t stream) {
    detail::check(sudp_close_stream(raw(), number(connection), stream));
  }

  /* Ends the stream at once. */
  void reset_stream(ConnectionId connection, uint16_t stream) {
    detail::check(sudp_reset_stream(raw(), number(connection), stream));
  }

  /* Changes the priority of the messages of this side. */
  void set_level(ConnectionId connection, uint16_t stream, Level level) {
    detail::check(sudp_set_level(raw(), number(connection), stream, static_cast<sudp_level>(level)));
  }

  /* Changes the most bytes per second of this side. 0 is no limit. */
  void set_rate(ConnectionId connection, uint16_t stream, uint64_t rate) {
    detail::check(sudp_set_rate(raw(), number(connection), stream, rate));
  }

  /* For functions of scorpio_udp_ffi.h. */
  sudp_endpoint * raw() const noexcept { return _handle ? _handle->raw : nullptr; }

private:
  std::shared_ptr<detail::Handle> _handle;

  static uint64_t number(ConnectionId connection) noexcept { return static_cast<uint64_t>(connection); }

  std::optional<Event> next_event(int32_t timeout_ms) {
    sudp_event event{ };
    switch (detail::check(sudp_next_event(raw(), timeout_ms, &event))) {
      case SUDP_OK:
        return translate(event);
      case SUDP_ENDED:
        _handle->ended.store(true);
        return std::nullopt;
      default:
        return std::nullopt;
    }
  }

  Event translate(const sudp_event & event) const {
    const auto connection = static_cast<ConnectionId>(event.connection);
    const auto stream = event.stream;
    std::optional<Reason> reason;
    if (event.reason != SUDP_REASON_NONE) {
      reason = static_cast<Reason>(event.reason);
    }
    const auto cause = static_cast<Cause>(event.cause);
    switch (event.kind) {
      case SUDP_EVENT_CONNECTED:
        return Connected{ connection, Address(event.address), event.awaited != 0 };
      case SUDP_EVENT_CONNECT_FAILED:
        return ConnectFailed{ Address(event.address), reason };
      case SUDP_EVENT_ENDED:
        return ConnectionEnded{ connection, cause, reason, Remains(_handle, connection) };
      case SUDP_EVENT_STREAM_ASKED:
        return StreamAsked{ connection, stream, static_cast<Qos>(event.qos) };
      case SUDP_EVENT_STREAM_WITHDRAWN:
        return StreamWithdrawn{ connection, stream };
      case SUDP_EVENT_STREAM_OPENED:
        return StreamOpened{ connection, stream };
      case SUDP_EVENT_STREAM_PEER_CLOSES:
        return StreamPeerCloses{ connection, stream };
      case SUDP_EVENT_STREAM_READABLE:
        return Readable{ connection, stream };
      case SUDP_EVENT_STREAM_WRITABLE:
        return Writable{ connection, stream };
      case SUDP_EVENT_STREAM_ENDED: {
        const auto end = static_cast<End>(event.end);
        return StreamEnded{ connection, stream, end, reason,
          end == End::Connection ? std::optional<Cause>(cause) : std::nullopt, event.unconfirmed };
      }
      default:
        throw std::logic_error("scorpio_udp: the header and the library are not of the same version");
    }
  }
};

}  // namespace scorpio_udp

#endif  // SCORPIO_UDP_FFI__SCORPIO_UDP_HPP_
