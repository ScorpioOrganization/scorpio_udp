#pragma once

#include <gtest/gtest.h>

#include <chrono>
#include <cstdint>
#include <deque>
#include <iterator>
#include <optional>
#include <stdexcept>
#include <string>
#include <typeinfo>
#include <utility>
#include <variant>
#include <vector>

#include <scorpio_udp_ffi/scorpio_udp.hpp>

/* One side of a test: an endpoint and the events that nobody asked for yet. */
class Side {
public:
  using Clock = std::chrono::steady_clock;

  scorpio_udp::Endpoint endpoint;

  explicit Side(
    const scorpio_udp::Config & config = scorpio_udp::Config(), const std::string & address = "127.0.0.1:0")
  : endpoint(address, config) { }

  /* Waits for the next event of this kind. Others are kept for later. */
  template<typename E>
  E wait(std::chrono::milliseconds timeout = std::chrono::seconds(20)) {
    const auto deadline = Clock::now() + timeout;
    for (auto it = _events.begin();; ) {
      for (; it != _events.end(); ++it) {
        if (auto * found = std::get_if<E>(&*it)) {
          E event = std::move(*found);
          _events.erase(it);
          return event;
        }
      }
      auto event = endpoint.next_for(deadline - Clock::now());
      if (!event) {
        throw std::runtime_error(
          std::string("no event of the kind ") + typeid(E).name() + (endpoint.has_ended() ? ", ended" : " in time"));
      }
      _events.push_back(std::move(*event));
      it = std::prev(_events.end());
    }
  }

  /* Whether an event of this kind came or comes in this time. */
  template<typename E>
  bool sees(std::chrono::milliseconds timeout) {
    try {
      wait<E>(timeout);
      return true;
    } catch (const std::runtime_error &) {
      return false;
    }
  }

  /* Waits for the next message of this stream. */
  std::vector<uint8_t> receive(scorpio_udp::ConnectionId connection, uint16_t stream) {
    const auto deadline = Clock::now() + std::chrono::seconds(20);
    while (true) {
      if (auto message = endpoint.recv(connection, stream)) {
        return { message->begin(), message->end() };
      }
      if (Clock::now() > deadline) {
        throw std::runtime_error("no message in time");
      }
      // Other events stay for later. A message is found by the next look, whatever woke this up.
      if (auto event = endpoint.next_for(deadline - Clock::now())) {
        _events.push_back(std::move(*event));
      }
    }
  }

  /* Sends and waits for room. */
  template<typename Bytes>
  void send(scorpio_udp::ConnectionId connection, uint16_t stream, const Bytes & bytes) {
    while (true) {
      const auto result = endpoint.send(connection, stream, bytes);
      if (result == scorpio_udp::SendResult::Ok) {
        return;
      }
      if (result != scorpio_udp::SendResult::Full) {
        throw std::runtime_error("the message was refused");
      }
      wait<scorpio_udp::Writable>();
    }
  }

private:
  std::deque<scorpio_udp::Event> _events;
};

/* Two sides with a connection. */
struct Pair {
  Side client;
  Side server;
  scorpio_udp::ConnectionId from_client{ };
  scorpio_udp::ConnectionId from_server{ };

  explicit Pair(
    const scorpio_udp::Config & client_config = scorpio_udp::Config(),
    const scorpio_udp::Config & server_config = scorpio_udp::Config())
  : client(client_config), server(server_config) {
    connect(server.endpoint.address());
  }

  /* `through` leads to the server. */
  void connect(const scorpio_udp::Address & through) {
    client.endpoint.connect(through);
    const auto connected = client.wait<scorpio_udp::Connected>();
    EXPECT_TRUE(connected.awaited);
    EXPECT_EQ(connected.address, through);
    from_client = connected.connection;
    const auto accepted = server.wait<scorpio_udp::Connected>();
    EXPECT_FALSE(accepted.awaited);
    from_server = accepted.connection;
  }

  /* Opens a stream from the client and accepts it. */
  void open(
    uint16_t stream, scorpio_udp::Qos qos, const scorpio_udp::StreamConfig & config = scorpio_udp::StreamConfig()) {
    ASSERT_EQ(client.endpoint.open(from_client, stream, qos, config), scorpio_udp::OpenResult::Ok);
    const auto asked = server.wait<scorpio_udp::StreamAsked>();
    EXPECT_EQ(asked.connection, from_server);
    ASSERT_EQ(asked.stream, stream);
    EXPECT_EQ(asked.qos, qos);
    ASSERT_EQ(server.endpoint.accept(from_server, stream, config), scorpio_udp::OpenResult::Ok);
    EXPECT_EQ(client.wait<scorpio_udp::StreamOpened>().stream, stream);
  }
};
