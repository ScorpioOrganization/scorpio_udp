/*
 * ScorpioUdp for C: messages over UDP, in streams with different delivery modes. For C++ there is scorpio_udp.hpp.
 *
 * Rules
 * - No call waits, except sudp_start_udp for a moment, sudp_next_event, sudp_shutdown and sudp_free.
 * - Every function can be called from any thread, also at the same time as others. Only sudp_free must be the last one.
 * - What happens comes from sudp_next_event. Somebody has to call it, or streams of peers are never answered and the
 *   events pile up.
 * - Pointers belong to the caller and are used only during the call. Unless it says otherwise, NULL gives SUDP_INVALID.
 * - A function that gives something through a pointer writes it only when it returns SUDP_OK.
 * - No panic of Rust leaves the library. SUDP_PANIC means a bug in it, in this call or in the thread of the endpoint:
 *   the endpoint is broken and every later call on it gives SUDP_PANIC. Only sudp_shutdown, which still closes the
 *   socket, and sudp_free are left. Running out of memory ends the program.
 * - The thread of an endpoint takes no signals. Do not end a thread with pthread_cancel while it is in a call.
 * - An unknown connection is not SUDP_INVALID, because it can end at any time. Calls that have no other answer do
 *   nothing then and give SUDP_OK.
 */
#ifndef SCORPIO_UDP_FFI__SCORPIO_UDP_FFI_H_
#define SCORPIO_UDP_FFI__SCORPIO_UDP_FFI_H_

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The version of the library as a static string. The caller must not free it. */
const char * scorpio_udp_ffi_version(void);

/* ---- Results ---- */

typedef uint32_t sudp_status;
enum {
  SUDP_OK = 0,
  /* A wrong argument: NULL, or a number outside its range. */
  SUDP_INVALID = 1,
  /* A bug in the library, see above. */
  SUDP_PANIC = 2,
  /* The system refused something, see the text. */
  SUDP_SYSTEM = 3,
  /* sudp_recv: no message now. sudp_next_event: no event in time. */
  SUDP_EMPTY = 4,
  /* sudp_next_event: the endpoint has ended, by sudp_shutdown or an error of the socket. */
  SUDP_ENDED = 5,
  /* sudp_send: no room now. SUDP_EVENT_STREAM_WRITABLE comes when it is worth to try again. */
  SUDP_FULL = 6,
  /* sudp_send: it can never be sent, it has more fragments than the window of the peer. */
  SUDP_TOO_LARGE = 7,
  /* sudp_send: the stream is not open, not yet or not any more. */
  SUDP_CLOSED = 8,
  /* sudp_open, sudp_accept: there is no such connection, or it closes. */
  SUDP_NOT_CONNECTED = 9,
  /* sudp_open: the number is in use. */
  SUDP_NUMBER_BUSY = 10,
  /* sudp_accept: the peer does not ask for this stream, or not any more. */
  SUDP_NOTHING_WAITS = 11
};

/* How the messages of a stream are delivered. */
typedef uint32_t sudp_qos;
enum {
  /* Best effort, any order. */
  SUDP_UNRELIABLE = 0,
  /* Best effort, never an older message after a newer one. */
  SUDP_LATEST_ONLY = 1,
  /* Exactly once, any order. */
  SUDP_RELIABLE_UNORDERED = 2,
  /* Exactly once, in order. */
  SUDP_RELIABLE_ORDERED = 3,
  /* The newest message always arrives, older ones may be skipped. */
  SUDP_RELIABLE_LATEST_ONLY = 4
};

/* Which streams send first. Only for the messages of this side. */
typedef uint32_t sudp_level;
enum {
  SUDP_LEVEL_HIGH = 0,
  SUDP_LEVEL_NORMAL = 1,
  SUDP_LEVEL_LOW = 2
};

/* Why the peer said no or ended something. */
typedef uint32_t sudp_reason;
enum {
  /* A regular end. */
  SUDP_REASON_CLOSED = 0,
  /* It takes no connections. */
  SUDP_REASON_NOT_ACCEPTING = 1,
  /* Too many wait there. */
  SUDP_REASON_BUSY = 2,
  /* Both sides opened the stream with different modes. */
  SUDP_REASON_QOS_MISMATCH = 3,
  /* It took too long. */
  SUDP_REASON_TIMEOUT = 4,
  /* A newer connection took over. */
  SUDP_REASON_REPLACED = 5,
  /* This side broke the protocol. */
  SUDP_REASON_PROTOCOL_ERROR = 6,
  /* Ended at once. */
  SUDP_REASON_RESET = 7,
  /* The program there said no. */
  SUDP_REASON_REFUSED = 8,
  /* The peer gave none. */
  SUDP_REASON_NONE = 255
};

/* Why a connection ended. */
typedef uint32_t sudp_cause;
enum {
  /* This side closed it. */
  SUDP_CAUSE_CLOSED = 0,
  /* The peer closed it, see `reason`. */
  SUDP_CAUSE_CLOSED_BY_PEER = 1,
  /* Nothing arrived for too long. */
  SUDP_CAUSE_IDLE_TIMEOUT = 2,
  /* The peer does not know the connection any more. */
  SUDP_CAUSE_PEER_RESTARTED = 3,
  /* A newer connection to the same peer took over. */
  SUDP_CAUSE_REPLACED = 4,
  /* The peer broke the protocol. */
  SUDP_CAUSE_PROTOCOL_ERROR = 5,
  /* The socket failed, see sudp_error. */
  SUDP_CAUSE_SOCKET_ERROR = 6
};

/* Why a stream ended or was not opened. */
typedef uint32_t sudp_end;
enum {
  /* Both sides sent everything and know that it arrived. */
  SUDP_END_CLOSED = 0,
  /* The peer turned it down, see `reason`. */
  SUDP_END_REFUSED = 1,
  /* The peer ended it at once, see `reason`. */
  SUDP_END_PEER_RESET = 2,
  /* This side ended it at once. */
  SUDP_END_RESET = 3,
  /* The two sides opened it with different modes. */
  SUDP_END_QOS_MISMATCH = 4,
  /* The peer did nothing for too long. */
  SUDP_END_TIMEOUT = 5,
  /* The peer broke the protocol. */
  SUDP_END_PROTOCOL_ERROR = 6,
  /* The whole connection ended, see `cause`. */
  SUDP_END_CONNECTION = 7
};

/* ---- Addresses ---- */

typedef struct {
  /* An IPv4 address uses the first 4 bytes. */
  uint8_t ip[16];
  /* Only for IPv6 addresses of one link (fe80::), otherwise 0. */
  uint32_t scope_id;
  uint16_t port;
  /* 4 or 6. */
  uint8_t version;
} sudp_address;

/* Enough for every address as text, with the end. */
#define SUDP_ADDRESS_TEXT 64

/* Reads "192.168.1.2:5000" or "[::1]:5000". No names. */
sudp_status sudp_address_parse(const char * text, sudp_address * address);
/* Writes it in the same form. SUDP_INVALID if `size` is too small. */
sudp_status sudp_address_format(const sudp_address * address, char * text, size_t size);

/* ---- Settings ---- */

/* Settings of an endpoint. Always start with sudp_config_init, which writes the default values. */
typedef struct {
  /* A connection ends after this time without a datagram, 200 to 600000. Default 5000. The smaller value of the two sides
   * counts, but on a slow link it is never less than the time for three attempts to reach the peer. */
  uint32_t idle_timeout_ms;
  /* The largest datagram that this side can receive, 64 to 1472, on an IPv6 socket at most
   * 1452. Default 1200. */
  uint16_t max_datagram;
  /* The longest time that a confirmation waits for company, at most 1000. Default 25. */
  uint16_t max_ack_delay_ms;
  /* Peers may connect, 0 or 1. Default 1. A side that only connects sets 0. */
  uint8_t accept_connections;
  /* When sudp_connect gives up. 0: never. Default 5 s. A peer that says no is asked again until then, because it may
   * change its mind, so its reason comes at the end of this time and never with 0. */
  uint64_t connect_timeout_us;
  /* How long an answered request for a connection is remembered. Default 5 s. */
  uint64_t half_open_timeout_us;
  /* How long the peer may take to answer sudp_open. Default 5 s. */
  uint64_t open_timeout_us;
  /* How long the peer may do nothing while a stream or a connection closes. Default 5 s. */
  uint64_t close_timeout_us;
  /* The round trip time that is assumed before one was measured. Default 100 ms. */
  uint64_t initial_rtt_us;
  /* The most bytes per second to one peer. 0: no limit, the default. */
  uint64_t max_rate;
  /* Connections and requests for them together. Default 64. */
  uint32_t max_connections;
  /* Peers that asked for a connection and sent nothing since. Default 64. */
  uint32_t max_half_open;
  /* Connections whose SUDP_EVENT_CONNECTED nobody took yet. Default 64. */
  uint32_t max_waiting_connections;
  /* Streams of one connection that the program did not answer yet. Default 1024. */
  uint32_t max_waiting_streams;
  /* Buffers of the socket in bytes. The system gives at most net.core.rmem_max and wmem_max. Default 4 MiB. */
  uint32_t socket_recv_buffer;
  uint32_t socket_send_buffer;
} sudp_config;

void sudp_config_init(sudp_config * config);

/* Settings of a stream. The two sides can have different ones. Always start with sudp_stream_config_init. A fragment is
 * at most 17 bytes smaller than a datagram. */
typedef struct {
  /* Reliable modes without LATEST_ONLY: how many fragments are queued or not confirmed before sudp_send gives
   * SUDP_FULL, 1 to 2^30 - 1. A larger message is taken when there is nothing else. Default 4096. */
  uint32_t buffer;
  /* The same modes: how many fragments that were never sent are queued before sudp_send gives SUDP_FULL. A small number
   * keeps old messages from waiting here when the link is slow. Default UINT32_MAX, no limit. */
  uint32_t unsent;
  /* Fragments that this side is ready to hold, at least 1. It limits the largest message of the peer. Default 4096. */
  uint16_t window;
  /* SUDP_UNRELIABLE: how many messages wait to be sent or read before the oldest is dropped, at least 1. Default 16. */
  uint16_t depth;
  /* Default SUDP_LEVEL_NORMAL. */
  sudp_level level;
  /* The most bytes per second of this side. 0: no limit, the default. */
  uint64_t rate;
  /* How long a best-effort stream waits for a missing fragment. Default 500 ms. */
  uint64_t reassembly_timeout_us;
} sudp_stream_config;

void sudp_stream_config_init(sudp_stream_config * config);

/* ---- Endpoint ---- */

/* A UDP socket with all its connections, and the thread that serves them. */
typedef struct sudp_endpoint sudp_endpoint;

/* Opens a socket. Port 0 lets the system choose, see sudp_local_address. `config` can be NULL for the default.
 *
 * SUDP_SYSTEM or SUDP_INVALID come with a text for people in `error`, which is cut to `error_size` and always ends with 0.
 * `error` can be NULL. */
sudp_status sudp_start_udp(
  const sudp_address * address, const sudp_config * config, sudp_endpoint ** endpoint, char * error, size_t error_size);

sudp_status sudp_local_address(const sudp_endpoint * endpoint, sudp_address * address);

/* Ends every connection at once, tells the peers, and closes the socket. Waits for that, at most about a second. Later
 * sudp_next_event gives the events that are left and then SUDP_ENDED, also to threads that wait in it. To deliver what is
 * queued, call sudp_close first and wait for SUDP_EVENT_ENDED. */
sudp_status sudp_shutdown(sudp_endpoint * endpoint);

/* sudp_shutdown, and frees the endpoint. Nothing may use it any more, or its descriptor. NULL does nothing. */
void sudp_free(sudp_endpoint * endpoint);

/* Why the socket failed, as text for people that is cut to `size`. SUDP_EMPTY if it did not. */
sudp_status sudp_error(const sudp_endpoint * endpoint, char * text, size_t size);

/* Connections that take memory: those that live, those that just ended, and those not released. */
sudp_status sudp_connection_count(const sudp_endpoint * endpoint, size_t * count);

/* Datagrams that made no sense and were dropped. */
sudp_status sudp_dropped_datagrams(const sudp_endpoint * endpoint, uint64_t * count);

/* ---- Events ---- */

typedef uint32_t sudp_event_kind;
enum {
  /* A connection is there: `connection`, `address`, `awaited`. It lives until SUDP_EVENT_ENDED. */
  SUDP_EVENT_CONNECTED = 0,
  /* sudp_connect gave up: `address`, `reason`, which is SUDP_REASON_NONE if the peer did not answer. */
  SUDP_EVENT_CONNECT_FAILED = 1,
  /* The connection ended: `connection`, `cause`, `reason`. Before it, each stream that was opened or accepted gave
   * SUDP_EVENT_STREAM_ENDED. One that was only asked for gives nothing. Messages that arrived can still be read. Then call sudp_release. */
  SUDP_EVENT_ENDED = 2,
  /* The peer wants to open a stream: `connection`, `stream`, `qos`. Answer with sudp_accept or sudp_refuse. */
  SUDP_EVENT_STREAM_ASKED = 3,
  /* The peer does not want it any more: `connection`, `stream`. */
  SUDP_EVENT_STREAM_WITHDRAWN = 4,
  /* The stream is open: `connection`, `stream`. Not after sudp_accept, which opens it at once. */
  SUDP_EVENT_STREAM_OPENED = 5,
  /* The peer closes the stream, so sudp_send takes no more: `connection`, `stream`. */
  SUDP_EVENT_STREAM_PEER_CLOSES = 6,
  /* There are messages: `connection`, `stream`. This comes again only after sudp_recv gave SUDP_EMPTY. */
  SUDP_EVENT_STREAM_READABLE = 7,
  /* After SUDP_FULL, once: there is room again: `connection`, `stream`. */
  SUDP_EVENT_STREAM_WRITABLE = 8,
  /* The stream is over or was not opened: `connection`, `stream`, `end`, `reason`, `cause`, `unconfirmed`. What arrived
   * can still be read until the number is opened again. */
  SUDP_EVENT_STREAM_ENDED = 9
};

/* What an event does not name is 0, and `reason` is SUDP_REASON_NONE. */
typedef struct {
  sudp_event_kind kind;
  sudp_qos qos;
  /* Names the connection. Never used again and never 0. */
  uint64_t connection;
  /* How many own messages the program of the peer may not have. It can be too high, never too low. */
  uint64_t unconfirmed;
  sudp_end end;
  sudp_cause cause;
  sudp_reason reason;
  sudp_address address;
  uint16_t stream;
  /* 1 if it is the answer to sudp_connect. */
  uint8_t awaited;
} sudp_event;

/* The next event. Sleeps until there is one, at most `timeout_ms`: 0 does not wait, and a negative number waits without
 * limit. A signal does not end the wait. If several threads call it, each event goes to one of them. */
sudp_status sudp_next_event(sudp_endpoint * endpoint, int32_t timeout_ms, sudp_event * event);

/* A descriptor for poll, epoll and the like: readable while there may be events. It stays readable until sudp_next_event
 * gives SUDP_EMPTY, and after the end. Do not read from it or close it. -1 if `endpoint` is NULL. */
int sudp_event_fd(const sudp_endpoint * endpoint);

/* ---- Connections ---- */

/* Wants a connection. The answer is SUDP_EVENT_CONNECTED, also when there is one already, or
 * SUDP_EVENT_CONNECT_FAILED after connect_timeout_us. */
sudp_status sudp_connect(sudp_endpoint * endpoint, const sudp_address * address);
/* The result of sudp_connect is not wanted any more. A connection that stands already stays. */
sudp_status sudp_cancel(sudp_endpoint * endpoint, const sudp_address * address);
/* Accepts no new messages or streams, delivers what is queued in both directions, and ends the connection. Messages that
 * arrive still have to be read. */
sudp_status sudp_close(sudp_endpoint * endpoint, uint64_t connection);
/* Ends the connection at once. */
sudp_status sudp_abort(sudp_endpoint * endpoint, uint64_t connection);
/* Lets go of a connection and its unread messages. Call it once after SUDP_EVENT_ENDED. The memory is free at once, or a
 * few seconds later if this side ended the connection, because it still answers the peer. After sudp_shutdown only
 * sudp_free frees it. */
sudp_status sudp_release(sudp_endpoint * endpoint, uint64_t connection);

/* What a connection did since it began. The share of its packets that get lost is lost / (lost + acknowledged), and for
 * those of the peer it is missing / (missing + received). For the last seconds take the differences between two calls. */
typedef struct {
  /* The smoothed round trip time, 0 before the first one was measured. */
  uint64_t round_trip_us;
  /* How much the round trip time varies. */
  uint64_t variation_us;
  /* Packets to the peer, also those that get lost, and their bytes. The headers of UDP and IP do not count. */
  uint64_t sent;
  uint64_t sent_bytes;
  /* Packets that arrived at the peer, and those that were given up, of which a few may only have been late. Packets that
   * carry only acknowledgements do not count in both. */
  uint64_t acknowledged;
  uint64_t lost;
  /* Packets of the peer, where one that comes twice counts once, and the bytes of all of them. */
  uint64_t received;
  uint64_t received_bytes;
  /* Packets of the peer that did not arrive although a later one did. It falls when one was only late. */
  uint64_t missing;
  /* Packets of the peer that arrived without their end. They are treated as lost, so missing has them too. Only a fault
   * of a network card or its driver does this. */
  uint64_t cut;
} sudp_statistics;

/* Also after the end of the connection. SUDP_NOT_CONNECTED if there is none, or it was released. */
sudp_status sudp_connection_statistics(
  const sudp_endpoint * endpoint, uint64_t connection, sudp_statistics * statistics);

/* ---- Streams ---- */

/* Opens a stream, or joins the peer if it asked for the same number and mode. The answer is SUDP_EVENT_STREAM_OPENED or
 * SUDP_EVENT_STREAM_ENDED. `config` can be NULL for the default. SUDP_INVALID, SUDP_NOT_CONNECTED or SUDP_NUMBER_BUSY if
 * there is no attempt. */
sudp_status sudp_open(
  sudp_endpoint * endpoint, uint64_t connection, uint16_t stream, sudp_qos qos, const sudp_stream_config * config);
/* Accepts the stream that the peer asked for. It is open at once. SUDP_INVALID, SUDP_NOT_CONNECTED or SUDP_NOTHING_WAITS
 * if it is not. */
sudp_status sudp_accept(
  sudp_endpoint * endpoint, uint64_t connection, uint16_t stream, const sudp_stream_config * config);
/* Turns down the stream that the peer asked for. */
sudp_status sudp_refuse(sudp_endpoint * endpoint, uint64_t connection, uint16_t stream);

/* Queues a copy of a message. (NULL, 0) is a valid empty one. SUDP_FULL, SUDP_TOO_LARGE or SUDP_CLOSED if it was not
 * taken. */
sudp_status sudp_send(
  sudp_endpoint * endpoint, uint64_t connection, uint16_t stream, const uint8_t * data, size_t size);

/* A message that arrived. It owns its memory, also after sudp_free. Copy the struct only to give it away. */
typedef struct {
  /* Never NULL in a message from sudp_recv, also when it is empty. */
  uint8_t * data;
  size_t size;
  /* For the library. */
  size_t capacity;
} sudp_message;

/* The next message, or SUDP_EMPTY. What nobody reads slows the sender down. An old message in `message` is not freed. */
sudp_status sudp_recv(sudp_endpoint * endpoint, uint64_t connection, uint16_t stream, sudp_message * message);
/* Frees a message and clears it, so that a second call does nothing. NULL does nothing. */
void sudp_message_free(sudp_message * message);

/* Accepts no new messages on the stream. It ends when everything arrived in both directions. */
sudp_status sudp_close_stream(sudp_endpoint * endpoint, uint64_t connection, uint16_t stream);
/* Ends the stream at once. */
sudp_status sudp_reset_stream(sudp_endpoint * endpoint, uint64_t connection, uint16_t stream);
/* Change the settings of a stream for the messages of this side. A `rate` of 0 is no limit. */
sudp_status sudp_set_level(sudp_endpoint * endpoint, uint64_t connection, uint16_t stream, sudp_level level);
sudp_status sudp_set_rate(sudp_endpoint * endpoint, uint64_t connection, uint16_t stream, uint64_t rate);

#ifdef __cplusplus
}
#endif

#endif  /* SCORPIO_UDP_FFI__SCORPIO_UDP_FFI_H_ */
