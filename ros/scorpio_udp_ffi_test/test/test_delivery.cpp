// Messages between two endpoints over UDP. The scenarios come from the tests of the C++ version of ScorpioUdp.
#include <gtest/gtest.h>

#include <algorithm>
#include <chrono>
#include <cstdint>
#include <optional>
#include <set>
#include <string>
#include <thread>
#include <vector>

#include "lossy_link.hpp"
#include "side.hpp"

using namespace std::chrono_literals;
using scorpio_udp::Qos;
using scorpio_udp::SendResult;
using Bytes = std::vector<uint8_t>;

namespace {
constexpr Qos ALL[] = { Qos::Unreliable, Qos::LatestOnly, Qos::ReliableUnordered, Qos::ReliableOrdered,
  Qos::ReliableLatestOnly };

/* Different at every place and for every number, so that parts of two messages cannot be mixed up. */
Bytes pattern(size_t size, uint32_t number) {
  Bytes bytes(size);
  uint32_t state = number * 2654435761u + 1;
  for (auto & byte : bytes) {
    state = state * 1664525u + 1013904223u;
    byte = static_cast<uint8_t>(state >> 24);
  }
  return bytes;
}

Bytes numbered(uint32_t number) {
  return { uint8_t(number), uint8_t(number >> 8), uint8_t(number >> 16), uint8_t(number >> 24) };
}

uint32_t number_of(const Bytes & bytes) {
  return bytes.at(0) | bytes.at(1) << 8 | bytes.at(2) << 16 | uint32_t(bytes.at(3)) << 24;
}
}  // namespace

TEST(Delivery, EveryModeWorksBothWays) {
  Pair pair;
  uint16_t stream = 7;
  for (const auto qos : ALL) {
    ASSERT_NO_FATAL_FAILURE(pair.open(stream, qos));
    for (const auto & message : { Bytes{ 1, 2, 3 }, pattern(5000, 1), Bytes{ } }) {
      pair.client.send(pair.from_client, stream, message);
      EXPECT_EQ(pair.server.receive(pair.from_server, stream), message);
      pair.server.send(pair.from_server, stream, message);
      EXPECT_EQ(pair.client.receive(pair.from_client, stream), message);
    }
    ++stream;
  }
}

TEST(Delivery, TheOrderIsKept) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(0, Qos::ReliableOrdered));
  for (uint32_t i = 0; i < 5000; ++i) {
    pair.client.send(pair.from_client, 0, numbered(i));
  }
  for (uint32_t i = 0; i < 5000; ++i) {
    ASSERT_EQ(number_of(pair.server.receive(pair.from_server, 0)), i);
  }
}

// The C++ version lost messages whose last fragment was full
TEST(Delivery, EverySizeAroundAFragmentArrives) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  ASSERT_NO_FATAL_FAILURE(pair.open(2, Qos::Unreliable));
  constexpr size_t FRAGMENT = 1200 - 17;
  for (const size_t fragments : { 1, 2, 5 }) {
    for (size_t size = fragments * FRAGMENT - 20; size <= fragments * FRAGMENT + 20; ++size) {
      const auto message = pattern(size, static_cast<uint32_t>(size));
      for (const auto stream : { uint16_t(1), uint16_t(2) }) {
        pair.client.send(pair.from_client, stream, message);
        ASSERT_EQ(pair.server.receive(pair.from_server, stream), message) << size;
      }
    }
  }
}

TEST(Delivery, LargeMessagesArriveInEveryMode) {
  Pair pair;
  for (const auto qos : ALL) {
    const auto stream = static_cast<uint16_t>(qos);
    ASSERT_NO_FATAL_FAILURE(pair.open(stream, qos));
    const auto message = pattern(1'000'000, stream);
    if (qos != Qos::Unreliable && qos != Qos::LatestOnly) {
      pair.client.send(pair.from_client, stream, message);
      ASSERT_EQ(pair.server.receive(pair.from_server, stream), message);
      continue;
    }
    // One lost fragment loses the message, and a small buffer of the system can overflow. So it gets several attempts
    std::optional<scorpio_udp::Message> arrived;
    for (int attempt = 0; attempt < 20 && !arrived; ++attempt) {
      pair.client.send(pair.from_client, stream, message);
      const auto deadline = Side::Clock::now() + 1s;
      while (!(arrived = pair.server.endpoint.recv(pair.from_server, stream)) && Side::Clock::now() < deadline) {
        std::this_thread::sleep_for(1ms);
      }
    }
    ASSERT_TRUE(arrived) << "mode " << stream;
    ASSERT_EQ(Bytes(arrived->begin(), arrived->end()), message);
  }
}

TEST(Delivery, ReliableModesSurviveABadLink) {
  Side client, server;
  LossyLink link(server.endpoint.address(), { 0.2, 0.1, 2ms });
  client.endpoint.connect(link.address());
  const auto from_client = client.wait<scorpio_udp::Connected>().connection;
  const auto from_server = server.wait<scorpio_udp::Connected>().connection;
  constexpr uint32_t MESSAGES = 300;
  for (const auto qos : { Qos::ReliableOrdered, Qos::ReliableUnordered, Qos::ReliableLatestOnly }) {
    const auto stream = static_cast<uint16_t>(qos);
    ASSERT_EQ(client.endpoint.open(from_client, stream, qos), scorpio_udp::OpenResult::Ok);
    ASSERT_EQ(server.wait<scorpio_udp::StreamAsked>().stream, stream);
    ASSERT_EQ(server.endpoint.accept(from_server, stream), scorpio_udp::OpenResult::Ok);
    client.wait<scorpio_udp::StreamOpened>();
    // Some with several fragments
    const auto message = [](uint32_t i) {
      auto bytes = numbered(i);
      const auto rest = pattern(i % 5 * 1000, i);
      bytes.insert(bytes.end(), rest.begin(), rest.end());
      return bytes;
    };
    for (uint32_t i = 0; i < MESSAGES; ++i) {
      client.send(from_client, stream, message(i));
    }
    std::vector<uint32_t> arrived;
    while (qos == Qos::ReliableLatestOnly ? arrived.empty() || arrived.back() != MESSAGES - 1 : arrived.size() < MESSAGES)
    {
      const auto bytes = server.receive(from_server, stream);
      arrived.push_back(number_of(bytes));
      ASSERT_EQ(bytes, message(arrived.back()));
    }
    EXPECT_EQ(std::set<uint32_t>(arrived.begin(), arrived.end()).size(), arrived.size()) << "none comes twice";
    if (qos != Qos::ReliableUnordered) {
      EXPECT_TRUE(std::is_sorted(arrived.begin(), arrived.end()));
    }
  }
  EXPECT_GT(link.lost(), 50u);
}

TEST(Delivery, BestEffortModesNeverShowDamageOnABadLink) {
  Side client, server;
  LossyLink link(server.endpoint.address(), { 0.05, 0.1, 1ms });
  client.endpoint.connect(link.address());
  const auto from_client = client.wait<scorpio_udp::Connected>().connection;
  const auto from_server = server.wait<scorpio_udp::Connected>().connection;
  for (const auto qos : { Qos::Unreliable, Qos::LatestOnly }) {
    const auto stream = static_cast<uint16_t>(qos);
    ASSERT_EQ(client.endpoint.open(from_client, stream, qos), scorpio_udp::OpenResult::Ok);
    server.wait<scorpio_udp::StreamAsked>();
    ASSERT_EQ(server.endpoint.accept(from_server, stream), scorpio_udp::OpenResult::Ok);
    client.wait<scorpio_udp::StreamOpened>();
    std::vector<uint32_t> arrived;
    // How many of them arrive depends on the speed of the computer: a stream may skip what is late
    const auto deadline = Side::Clock::now() + 60s;
    for (uint32_t i = 0; arrived.size() < 100; ++i) {
      ASSERT_LT(Side::Clock::now(), deadline) << "mode " << stream << ": " << arrived.size() << " of " << i << " arrived";
      auto message = numbered(i);
      const auto rest = pattern(3000, i);
      message.insert(message.end(), rest.begin(), rest.end());
      client.send(from_client, stream, message);
      std::this_thread::sleep_for(1ms);
      while (auto got = server.endpoint.recv(from_server, stream)) {
        const Bytes bytes(got->begin(), got->end());
        ASSERT_EQ(bytes.size(), 3004u);
        const auto number = number_of(bytes);
        ASSERT_EQ(Bytes(bytes.begin() + 4, bytes.end()), pattern(3000, number));
        arrived.push_back(number);
      }
    }
    EXPECT_EQ(std::set<uint32_t>(arrived.begin(), arrived.end()).size(), arrived.size()) << "none comes twice";
    if (qos == Qos::LatestOnly) {
      EXPECT_TRUE(std::is_sorted(arrived.begin(), arrived.end()));
    }
  }
}

TEST(Delivery, StreamsDoNotMix) {
  Pair pair;
  constexpr uint16_t STREAMS[] = { 0, 1, 2, 65535 };
  for (const auto stream : STREAMS) {
    ASSERT_NO_FATAL_FAILURE(pair.open(stream, stream % 2 ? Qos::ReliableOrdered : Qos::ReliableUnordered));
  }
  for (uint32_t i = 0; i < 200; ++i) {
    for (const auto stream : STREAMS) {
      pair.client.send(pair.from_client, stream, numbered(i << 16 | stream));
    }
  }
  for (const auto stream : STREAMS) {
    uint32_t sum = 0;
    for (uint32_t i = 0; i < 200; ++i) {
      const auto number = number_of(pair.server.receive(pair.from_server, stream));
      ASSERT_EQ(number & 0xffff, stream);
      sum += number >> 16;
    }
    EXPECT_EQ(sum, 199u * 200 / 2);
  }
}

// The C++ version blocked in send, so that a full buffer could stop the whole program
TEST(Delivery, AFullBufferIsAnAnswerAndWritableComesOnce) {
  Pair pair;
  scorpio_udp::StreamConfig config;
  config.buffer = 8;
  config.window = 8;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered, config));
  // Nobody reads at the server, so at some point there is no room for longer than an acknowledgement takes
  uint32_t sent = 0;
  do {
    auto result = SendResult::Ok;
    while ((result = pair.client.endpoint.send(pair.from_client, 1, numbered(sent))) == SendResult::Ok) {
      ++sent;
    }
    ASSERT_EQ(result, SendResult::Full);
    ASSERT_LT(sent, 100u);
  } while (pair.client.sees<scorpio_udp::Writable>(1s));
  EXPECT_GE(sent, 8u);
  for (uint32_t i = 0; i < sent; ++i) {
    ASSERT_EQ(number_of(pair.server.receive(pair.from_server, 1)), i);
  }
  pair.client.wait<scorpio_udp::Writable>();
  EXPECT_FALSE(pair.client.sees<scorpio_udp::Writable>(50ms));
  EXPECT_EQ(pair.client.endpoint.send(pair.from_client, 1, numbered(sent)), SendResult::Ok);
  EXPECT_EQ(number_of(pair.server.receive(pair.from_server, 1)), sent);
}

TEST(Delivery, AMessageLargerThanTheWindowOfThePeerIsRefused) {
  Pair pair;
  scorpio_udp::StreamConfig config;
  config.window = 4;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered, config));
  ASSERT_NO_FATAL_FAILURE(pair.open(2, Qos::Unreliable, config));
  for (const auto stream : { uint16_t(1), uint16_t(2) }) {
    const auto fits = pattern(4 * (1200 - 17), 1);
    EXPECT_EQ(pair.client.endpoint.send(pair.from_client, stream, pattern(fits.size() + 1, 2)), SendResult::TooLarge);
    EXPECT_EQ(pair.client.endpoint.send(pair.from_client, stream, fits), SendResult::Ok);
    EXPECT_EQ(pair.server.receive(pair.from_server, stream), fits);
  }
}

TEST(Delivery, ARateLimitHoldsAndCanBeLifted) {
  Pair pair;
  scorpio_udp::StreamConfig config;
  config.rate = 20'000;
  config.level = SUDP_LEVEL_HIGH;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered, config));
  const auto start = Side::Clock::now();
  for (uint32_t i = 0; i < 10; ++i) {
    pair.client.send(pair.from_client, 1, pattern(1000, i));
  }
  for (uint32_t i = 0; i < 10; ++i) {
    pair.server.receive(pair.from_server, 1);
  }
  EXPECT_GT(Side::Clock::now() - start, 250ms);
  pair.client.endpoint.set_rate(pair.from_client, 1, 0);
  pair.client.endpoint.set_level(pair.from_client, 1, scorpio_udp::Level::Low);
  const auto free = Side::Clock::now();
  for (uint32_t i = 0; i < 100; ++i) {
    pair.client.send(pair.from_client, 1, pattern(1000, i));
  }
  for (uint32_t i = 0; i < 100; ++i) {
    pair.server.receive(pair.from_server, 1);
  }
  EXPECT_LT(Side::Clock::now() - free, 4s);  // 5 s with the limit
}

TEST(Delivery, ThreadsShareAnEndpoint) {
  Pair pair;
  constexpr uint16_t THREADS = 4;
  constexpr uint32_t MESSAGES = 2000;
  for (uint16_t stream = 0; stream < THREADS; ++stream) {
    ASSERT_NO_FATAL_FAILURE(pair.open(stream, Qos::ReliableOrdered));
  }
  std::vector<std::thread> threads;
  for (uint16_t stream = 0; stream < THREADS; ++stream) {
    threads.emplace_back([&, stream] {
      for (uint32_t i = 0; i < MESSAGES; ++i) {
        // Writable goes to whoever waits for events, so this only tries again
        while (pair.client.endpoint.send(pair.from_client, stream, numbered(i)) == SendResult::Full) {
          std::this_thread::sleep_for(100us);
        }
      }
    });
  }
  for (uint16_t stream = 0; stream < THREADS; ++stream) {
    for (uint32_t i = 0; i < MESSAGES; ++i) {
      EXPECT_EQ(number_of(pair.server.receive(pair.from_server, stream)), i);
    }
  }
  for (auto & thread : threads) {
    thread.join();
  }
}
