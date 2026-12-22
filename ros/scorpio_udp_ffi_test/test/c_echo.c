/* A whole program in C: a client sends a message to a server and gets it back. Gives the line of the first failure. */
#include <string.h>

#include <scorpio_udp_ffi/scorpio_udp_ffi.h>

#define CHECK(condition) \
  do { \
    if (!(condition)) { \
      result = __LINE__; \
      goto end; \
    } \
  } while (0)

/* Waits for an event of this kind and drops the ones before it. */
static int wait_for(sudp_endpoint * endpoint, sudp_event_kind kind, sudp_event * event)
{
  while (sudp_next_event(endpoint, 10000, event) == SUDP_OK) {
    if (event->kind == kind) {
      return 1;
    }
  }
  return 0;
}

int c_echo(void)
{
  int result = 0;
  char error[200];
  sudp_address address;
  sudp_config config;
  sudp_event event;
  sudp_message message = { NULL, 0, 0 };
  sudp_endpoint * client = NULL;
  sudp_endpoint * server = NULL;
  uint64_t from_client, from_server;
  const char * text = "over and out";

  sudp_config_init(&config);
  CHECK(sudp_address_parse("127.0.0.1:0", &address) == SUDP_OK);
  CHECK(sudp_start_udp(&address, &config, &server, error, sizeof(error)) == SUDP_OK);
  CHECK(sudp_start_udp(&address, NULL, &client, NULL, 0) == SUDP_OK);
  CHECK(sudp_local_address(server, &address) == SUDP_OK);

  CHECK(sudp_connect(client, &address) == SUDP_OK);
  CHECK(wait_for(client, SUDP_EVENT_CONNECTED, &event) && event.awaited == 1);
  from_client = event.connection;
  CHECK(wait_for(server, SUDP_EVENT_CONNECTED, &event) && event.awaited == 0);
  from_server = event.connection;

  CHECK(sudp_open(client, from_client, 3, SUDP_RELIABLE_ORDERED, NULL) == SUDP_OK);
  CHECK(wait_for(server, SUDP_EVENT_STREAM_ASKED, &event));
  CHECK(event.stream == 3 && event.qos == SUDP_RELIABLE_ORDERED && event.connection == from_server);
  CHECK(sudp_accept(server, from_server, 3, NULL) == SUDP_OK);
  CHECK(wait_for(client, SUDP_EVENT_STREAM_OPENED, &event));

  CHECK(sudp_recv(server, from_server, 3, &message) == SUDP_EMPTY);
  CHECK(sudp_send(client, from_client, 3, (const uint8_t *)text, strlen(text)) == SUDP_OK);
  CHECK(wait_for(server, SUDP_EVENT_STREAM_READABLE, &event));
  CHECK(sudp_recv(server, from_server, 3, &message) == SUDP_OK);
  CHECK(sudp_send(server, from_server, 3, message.data, message.size) == SUDP_OK);
  sudp_message_free(&message);
  CHECK(message.data == NULL && message.size == 0);
  sudp_message_free(&message);

  CHECK(wait_for(client, SUDP_EVENT_STREAM_READABLE, &event));
  CHECK(sudp_recv(client, from_client, 3, &message) == SUDP_OK);
  CHECK(message.size == strlen(text) && memcmp(message.data, text, message.size) == 0);

  CHECK(sudp_close(client, from_client) == SUDP_OK);
  CHECK(wait_for(server, SUDP_EVENT_ENDED, &event));
  CHECK(event.cause == SUDP_CAUSE_CLOSED_BY_PEER && event.reason == SUDP_REASON_CLOSED);
  CHECK(sudp_release(server, from_server) == SUDP_OK);
  CHECK(sudp_shutdown(server) == SUDP_OK);
  CHECK(sudp_next_event(server, -1, &event) == SUDP_ENDED);

end:
  sudp_message_free(&message);
  sudp_free(client);
  sudp_free(server);
  return result;
}
