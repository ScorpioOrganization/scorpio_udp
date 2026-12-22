// What scorpio_udp.hpp adds to the C interface.
#include <gtest/gtest.h>
#include <signal.h>
#include <unistd.h>

#include <array>
#include <chrono>
#include <cstdint>
#include <optional>
#include <string>
#include <thread>
#include <type_traits>
#include <utility>
#include <vector>

#include "side.hpp"

using namespace std::chrono_literals;
using namespace scorpio_udp;  // NOLINT(build/namespaces)

extern "C" int c_echo(void);

static_assert(!std::is_copy_constructible_v<Endpoint> && !std::is_copy_constructible_v<Message>);
static_assert(!std::is_copy_constructible_v<Event> && std::is_nothrow_move_constructible_v<Event>);
static_assert(std::is_nothrow_move_assignable_v<Endpoint> && std::is_nothrow_move_assignable_v<Event>);

TEST(Wrapper, AProgramInCWorks) {
  EXPECT_EQ(c_echo(), 0) << "the line of c_echo.c that failed";
}

TEST(Wrapper, Addresses) {
  const Address address = "192.168.1.2:5000";
  EXPECT_EQ(address.to_string(), "192.168.1.2:5000");
  EXPECT_EQ(address.port(), 5000);
  EXPECT_EQ(address, Address(std::string("192.168.1.2:5000")));
  EXPECT_NE(address, "192.168.1.2:5001");
  EXPECT_NE(address, "192.168.1.3:5000");
  EXPECT_NE(Address("[::1]:1"), "[::2]:1");
  EXPECT_NE(Address("[fe80::1%1]:1"), "[fe80::1%2]:1");
  EXPECT_NE(Address("0.0.0.0:1"), "[::]:1");
  EXPECT_EQ(Address("[fe80::1%2]:1").to_string(), "[fe80::1%2]:1");
  EXPECT_EQ(Address().to_string(), "0.0.0.0:0");
  EXPECT_THROW(Address("localhost:1"), std::invalid_argument);
  EXPECT_THROW(Address(static_cast<const char *>(nullptr)), std::invalid_argument);
}

TEST(Wrapper, WrongSettingsAreExceptions) {
  Config config;
  config.max_datagram = 10;
  try {
    Endpoint endpoint("127.0.0.1:0", config);
    FAIL();
  } catch (const std::invalid_argument & e) {
    EXPECT_NE(std::string(e.what()).find("max_datagram"), std::string::npos) << e.what();
  }
  Pair pair;
  StreamConfig stream;
  stream.window = 0;
  EXPECT_THROW((void)pair.client.endpoint.open(pair.from_client, 1, Qos::Unreliable, stream), std::invalid_argument);
  EXPECT_THROW((void)pair.client.endpoint.open(pair.from_client, 1, static_cast<Qos>(9)), std::invalid_argument);
}

TEST(Wrapper, WhatCanBeSent) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  auto & endpoint = pair.client.endpoint;
  const auto id = pair.from_client;
  const auto text = [](const std::vector<uint8_t> & bytes) { return std::string(bytes.begin(), bytes.end()); };
  ASSERT_EQ(endpoint.send(id, 1, "literal"), SendResult::Ok);
  EXPECT_EQ(text(pair.server.receive(pair.from_server, 1)), "literal");
  ASSERT_EQ(endpoint.send(id, 1, std::string("a\0b", 3)), SendResult::Ok);
  EXPECT_EQ(text(pair.server.receive(pair.from_server, 1)), std::string("a\0b", 3));
  ASSERT_EQ(endpoint.send(id, 1, std::array<uint16_t, 2>{ 1, 2 }), SendResult::Ok);
  EXPECT_EQ(pair.server.receive(pair.from_server, 1).size(), 4u);
  ASSERT_EQ(endpoint.send(id, 1, nullptr, 0), SendResult::Ok);
  EXPECT_TRUE(pair.server.receive(pair.from_server, 1).empty());
  ASSERT_EQ(endpoint.send(id, 1, "back"), SendResult::Ok);
  pair.server.wait<Readable>();
  std::optional<Message> message;
  while (!(message = pair.server.endpoint.recv(pair.from_server, 1))) { }
  ASSERT_EQ(pair.server.endpoint.send(pair.from_server, 1, *message), SendResult::Ok);
  EXPECT_EQ(text(pair.client.receive(id, 1)), "back");
}

TEST(Wrapper, MovedMessages) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  ASSERT_EQ(pair.client.endpoint.send(pair.from_client, 1, std::vector<uint8_t>(5000, 1)), SendResult::Ok);
  ASSERT_EQ(pair.client.endpoint.send(pair.from_client, 1, std::vector<uint8_t>(10, 2)), SendResult::Ok);
  std::vector<Message> messages;
  while (messages.size() < 2) {
    if (auto message = pair.server.endpoint.recv(pair.from_server, 1)) {
      messages.push_back(std::move(*message));
    } else {
      pair.server.wait<Readable>();
    }
  }
  messages[0] = std::move(messages[1]);
  EXPECT_EQ(messages[0].size(), 10u);
  EXPECT_TRUE(messages[1].empty());
  EXPECT_EQ(messages[1].begin(), messages[1].end());
  auto & same = messages[0];
  messages[0] = std::move(same);
  ASSERT_EQ(messages[0].size(), 10u);
  EXPECT_EQ(messages[0].data()[9], 2);
}

TEST(Wrapper, MovedEndpoints) {
  Side side;
  const auto address = side.endpoint.address();
  Endpoint moved = std::move(side.endpoint);
  EXPECT_EQ(moved.address(), address);
  EXPECT_THROW(side.endpoint.connect(address), std::invalid_argument);
  EXPECT_THROW(side.endpoint.next(), std::invalid_argument);
  EXPECT_FALSE(side.endpoint.has_ended());
  EXPECT_EQ(side.endpoint.fd(), -1);
  // The one that was there ends, so its port is free
  Endpoint other("127.0.0.1:0");
  moved = std::move(other);
  Endpoint again(address);
  EXPECT_THROW(other.connect(address), std::invalid_argument);
}

TEST(Wrapper, AnEventOutlivesItsEndpoint) {
  std::optional<ConnectionEnded> ended;
  scorpio_udp::Address address;
  {
    Pair pair;
    address = pair.server.endpoint.address();
    pair.client.endpoint.abort(pair.from_client);
    ended.emplace(pair.server.wait<ConnectionEnded>());
  }
  Endpoint again(address);  // The socket is closed all the same
  ended.reset();
}

// A program that waits for signals in one place must get them, whatever it did first
TEST(Wrapper, SignalsStayWithTheProgram) {
  Endpoint endpoint("127.0.0.1:0");
  std::this_thread::sleep_for(50ms);  // A new thread takes no signals at first
  sigset_t set, before;
  sigemptyset(&set);
  sigaddset(&set, SIGUSR1);
  ASSERT_EQ(pthread_sigmask(SIG_BLOCK, &set, &before), 0);
  EXPECT_FALSE(sigismember(&before, SIGUSR2)) << "the mask of the caller is as it was";
  ASSERT_EQ(kill(getpid(), SIGUSR1), 0);  // Ends the program if the thread of the endpoint takes it
  const timespec timeout{ 5, 0 };
  EXPECT_EQ(sigtimedwait(&set, nullptr, &timeout), SIGUSR1);
  pthread_sigmask(SIG_SETMASK, &before, nullptr);
}

TEST(Wrapper, WaitsOfAllLengths) {
  Endpoint endpoint("127.0.0.1:0");
  EXPECT_FALSE(endpoint.next_for(-5s));
  EXPECT_FALSE(endpoint.next_for(std::chrono::nanoseconds::min()));
  const auto start = Side::Clock::now();
  EXPECT_FALSE(endpoint.next_for(20'000'001ns));
  EXPECT_GE(Side::Clock::now() - start, 20'000'001ns);
  EXPECT_FALSE(endpoint.has_ended());
  std::thread later([&] {
    std::this_thread::sleep_for(50ms);
    endpoint.shutdown();
  });
  EXPECT_FALSE(endpoint.next_for(std::chrono::hours::max()));
  EXPECT_GE(Side::Clock::now() - start, 50ms);
  EXPECT_TRUE(endpoint.has_ended());
  later.join();
}
