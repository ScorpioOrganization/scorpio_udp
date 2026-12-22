// How connections and streams begin and end. The scenarios come from the tests of the C++ version of ScorpioUdp.
#include <gtest/gtest.h>
#include <poll.h>

#include <chrono>
#include <cstdint>
#include <optional>
#include <string>
#include <thread>
#include <vector>

#include "lossy_link.hpp"
#include "side.hpp"

using namespace std::chrono_literals;
using namespace scorpio_udp;  // NOLINT(build/namespaces)
using Bytes = std::vector<uint8_t>;

namespace {
Config quick() {
  Config config;
  // Longer than a busy computer lets a thread wait
  config.idle_timeout_ms = 1000;
  config.connect_timeout_us = 1'000'000;
  config.open_timeout_us = 1'000'000;
  return config;
}

void expect_freed(Side & side) {
  // An ended connection still answers its peer for a moment
  const auto deadline = Side::Clock::now() + 20s;
  while (side.endpoint.connection_count() > 0 && Side::Clock::now() < deadline) {
    std::this_thread::sleep_for(5ms);
  }
  EXPECT_EQ(side.endpoint.connection_count(), 0u);
}
}  // namespace

TEST(Connections, ASecondConnectGivesTheSameConnection) {
  Pair pair;
  pair.client.endpoint.connect(pair.server.endpoint.address());
  const auto again = pair.client.wait<Connected>();
  EXPECT_TRUE(again.awaited);
  EXPECT_EQ(again.connection, pair.from_client);
  EXPECT_FALSE(pair.server.sees<Connected>(50ms));
}

TEST(Connections, BothSidesConnectAtOnce) {
  Side a, b;
  a.endpoint.connect(b.endpoint.address());
  b.endpoint.connect(a.endpoint.address());
  const auto from_a = a.wait<Connected>().connection;
  const auto from_b = b.wait<Connected>().connection;
  ASSERT_EQ(a.endpoint.open(from_a, 1, Qos::ReliableOrdered), OpenResult::Ok);
  ASSERT_EQ(b.wait<StreamAsked>().connection, from_b);
  ASSERT_EQ(b.endpoint.accept(from_b, 1), OpenResult::Ok);
  EXPECT_EQ(a.endpoint.send(from_a, 2, Bytes{ 1 }), SendResult::Closed);
  a.wait<StreamOpened>();
  a.send(from_a, 1, Bytes{ 1 });
  EXPECT_EQ(b.receive(from_b, 1), Bytes{ 1 });
}

TEST(Connections, APeerThatDoesNotAcceptSaysSo) {
  auto config = quick();
  config.accept_connections = 0;
  Side client(quick()), server(config);
  client.endpoint.connect(server.endpoint.address());
  const auto failed = client.wait<ConnectFailed>();
  EXPECT_EQ(failed.address, server.endpoint.address());
  EXPECT_EQ(failed.reason, Reason::NotAccepting);
}

TEST(Connections, APeerThatIsNotThereIsGivenUp) {
  Side client(quick());
  std::optional<Side> gone(std::in_place);
  const auto address = gone->endpoint.address();
  gone.reset();
  const auto start = Side::Clock::now();
  client.endpoint.connect(address);
  const auto failed = client.wait<ConnectFailed>();
  EXPECT_EQ(failed.address, address);
  EXPECT_EQ(failed.reason, std::nullopt);
  EXPECT_GE(Side::Clock::now() - start, 1s);
  // The same address works once somebody is there
  Side server(quick(), address.to_string());
  client.endpoint.connect(address);
  client.wait<Connected>();
  // Nobody wants to hear about this one any more
  client.endpoint.connect("127.0.0.1:1");
  client.endpoint.cancel("127.0.0.1:1");
  EXPECT_FALSE(client.sees<ConnectFailed>(1300ms));
}

TEST(Connections, SilenceEndsAConnectionOnBothSides) {
  Side client(quick()), server(quick());
  LossyLink link(server.endpoint.address(), { });
  client.endpoint.connect(link.address());
  const auto from_client = client.wait<Connected>().connection;
  server.wait<Connected>();
  // An idle connection stays for longer than the timeout
  EXPECT_FALSE(client.sees<ConnectionEnded>(2500ms));
  EXPECT_FALSE(server.sees<ConnectionEnded>(0ms));
  link.set({ 1, 0, 0us });
  const auto ended = client.wait<ConnectionEnded>();
  EXPECT_EQ(ended.connection, from_client);
  EXPECT_EQ(ended.cause, Cause::IdleTimeout);
  EXPECT_EQ(server.wait<ConnectionEnded>().cause, Cause::IdleTimeout);
}

TEST(Connections, APeerThatStartsAgainIsNoticedAndCanConnectAgain) {
  // The default timeouts on all sides: with the short ones a PING to the old program can meet the new one, which would be
  // PeerRestarted
  Side server;
  std::optional<Side> old(std::in_place);
  LossyLink link(server.endpoint.address(), { });
  old->endpoint.connect(link.address());
  old->wait<Connected>();
  const auto first = server.wait<Connected>().connection;
  // Without a word: the old program is cut off before it ends
  link.set({ 1, 0, 0us });
  old.reset();
  std::this_thread::sleep_for(200ms);  // Until the link has thrown away its last words
  link.set({ });
  // The new program has the same address, which is the one of the link
  Side fresh;
  fresh.endpoint.connect(link.address());
  fresh.wait<Connected>();
  const auto second = server.wait<Connected>().connection;
  EXPECT_NE(first, second);
  const auto ended = server.wait<ConnectionEnded>();
  EXPECT_EQ(ended.connection, first);
  EXPECT_EQ(ended.cause, Cause::Replaced);
  EXPECT_FALSE(server.sees<ConnectionEnded>(1500ms)) << "the new connection stays";
}

TEST(Connections, CloseDeliversEverythingFirst) {
  Pair pair(quick(), quick());
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  for (uint8_t i = 0; i < 100; ++i) {
    pair.client.send(pair.from_client, 1, Bytes(5000, i));
  }
  pair.client.endpoint.close(pair.from_client);
  EXPECT_EQ(pair.client.endpoint.send(pair.from_client, 1, Bytes{ 1 }), SendResult::Closed);
  EXPECT_EQ(pair.client.endpoint.open(pair.from_client, 2, Qos::Unreliable), OpenResult::NotConnected);
  EXPECT_EQ(pair.server.wait<StreamPeerCloses>().stream, 1);
  for (uint8_t i = 0; i < 100; ++i) {
    ASSERT_EQ(pair.server.receive(pair.from_server, 1), Bytes(5000, i));
  }
  const auto stream = pair.client.wait<StreamEnded>();
  EXPECT_EQ(stream.end, End::Closed);
  EXPECT_EQ(stream.unconfirmed, 0u);
  EXPECT_EQ(stream.cause, std::nullopt);
  {
    const auto ended = pair.client.wait<ConnectionEnded>();
    EXPECT_EQ(ended.cause, Cause::Closed);
    EXPECT_EQ(ended.reason, std::nullopt);
    const auto peer = pair.server.wait<ConnectionEnded>();
    EXPECT_EQ(peer.cause, Cause::ClosedByPeer);
    EXPECT_EQ(peer.reason, Reason::Closed);
    EXPECT_EQ(pair.client.endpoint.open(pair.from_client, 2, Qos::Unreliable), OpenResult::NotConnected);
  }
  expect_freed(pair.client);
  expect_freed(pair.server);
}

TEST(Connections, MessagesCanBeReadAsLongAsTheEndIsKept) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  ASSERT_NO_FATAL_FAILURE(pair.open(2, Qos::ReliableOrdered));
  pair.client.send(pair.from_client, 1, Bytes{ 1 });
  pair.client.send(pair.from_client, 1, Bytes{ 2 });
  pair.client.send(pair.from_client, 1, Bytes{ 3 });
  EXPECT_EQ(pair.server.receive(pair.from_server, 1), Bytes{ 1 });
  // The others were sent before this one, so they are there too
  pair.client.send(pair.from_client, 2, Bytes{ 4 });
  EXPECT_EQ(pair.server.receive(pair.from_server, 2), Bytes{ 4 });
  pair.client.endpoint.abort(pair.from_client);
  std::optional<ConnectionEnded> ended(pair.server.wait<ConnectionEnded>());
  EXPECT_EQ(ended->cause, Cause::ClosedByPeer);
  EXPECT_EQ(pair.server.receive(pair.from_server, 1), Bytes{ 2 });
  ConnectionEnded moved = std::move(*ended);
  ended.reset();
  EXPECT_EQ(pair.server.receive(pair.from_server, 1), Bytes{ 3 });
  EXPECT_FALSE(pair.server.endpoint.recv(pair.from_server, 1));
  EXPECT_GE(pair.server.endpoint.connection_count(), 1u);
  { const auto last = std::move(moved); }
  expect_freed(pair.server);
}

TEST(Connections, StatisticsCountWhatWasSentAndReceived) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  pair.client.send(pair.from_client, 1, Bytes(5000, 7));
  EXPECT_EQ(pair.server.receive(pair.from_server, 1), Bytes(5000, 7));
  const auto sender = pair.client.endpoint.statistics(pair.from_client);
  const auto receiver = pair.server.endpoint.statistics(pair.from_server);
  ASSERT_TRUE(sender && receiver);
  EXPECT_GT(sender->sent, 4u);
  EXPECT_GT(sender->sent_bytes, 5000u);
  EXPECT_GT(receiver->received_bytes, 5000u);
  EXPECT_GT(receiver->received, 4u);
  EXPECT_FALSE(pair.client.endpoint.statistics(ConnectionId{ 12345 }));
}

TEST(Connections, ThePeersLearnThatAnEndpointIsGone) {
  for (int round = 0; round < 20; ++round) {
    std::optional<Pair> pair(std::in_place);
    ASSERT_NO_FATAL_FAILURE(pair->open(1, Qos::ReliableOrdered));
    ASSERT_EQ(pair->client.endpoint.send(pair->from_client, 1, Bytes(3000, 1)), SendResult::Ok);
    Side server = std::move(pair->server);
    const auto start = Side::Clock::now();
    pair.reset();
    const auto stream = server.wait<StreamEnded>();
    EXPECT_EQ(stream.end, End::Connection);
    EXPECT_EQ(stream.cause, Cause::ClosedByPeer);
    EXPECT_EQ(server.wait<ConnectionEnded>().cause, Cause::ClosedByPeer);
    EXPECT_LT(Side::Clock::now() - start, 4s) << "sooner than by the timeout";
  }
}

TEST(Streams, NothingArrivesBeforeTheStreamIsAccepted) {
  Pair pair;
  ASSERT_EQ(pair.client.endpoint.open(pair.from_client, 1, Qos::ReliableOrdered), OpenResult::Ok);
  EXPECT_EQ(pair.client.endpoint.open(pair.from_client, 1, Qos::ReliableOrdered), OpenResult::NumberBusy);
  pair.server.wait<StreamAsked>();
  EXPECT_FALSE(pair.client.sees<StreamOpened>(50ms));
  EXPECT_EQ(pair.server.endpoint.accept(pair.from_server, 2), OpenResult::NothingWaits);
  ASSERT_EQ(pair.server.endpoint.accept(pair.from_server, 1), OpenResult::Ok);
  EXPECT_EQ(pair.server.endpoint.accept(pair.from_server, 1), OpenResult::NothingWaits);
  EXPECT_EQ(pair.client.wait<StreamOpened>().stream, 1);
}

TEST(Streams, ARefusedStreamEndsAndItsNumberIsFree) {
  Pair pair;
  ASSERT_EQ(pair.client.endpoint.open(pair.from_client, 1, Qos::ReliableOrdered), OpenResult::Ok);
  pair.server.wait<StreamAsked>();
  pair.server.endpoint.refuse(pair.from_server, 1);
  const auto ended = pair.client.wait<StreamEnded>();
  EXPECT_EQ(ended.connection, pair.from_client);
  EXPECT_EQ(ended.stream, 1);
  EXPECT_EQ(ended.end, End::Refused);
  EXPECT_EQ(ended.reason, Reason::Refused);
  EXPECT_EQ(pair.client.endpoint.send(pair.from_client, 1, Bytes{ 1 }), SendResult::Closed);
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::Unreliable));
}

TEST(Streams, BothSidesOpenTheSameStream) {
  Pair pair;
  ASSERT_EQ(pair.client.endpoint.open(pair.from_client, 1, Qos::ReliableOrdered), OpenResult::Ok);
  ASSERT_EQ(pair.server.endpoint.open(pair.from_server, 1, Qos::ReliableOrdered), OpenResult::Ok);
  pair.client.wait<StreamOpened>();
  pair.server.wait<StreamOpened>();
  pair.client.send(pair.from_client, 1, Bytes{ 1 });
  EXPECT_EQ(pair.server.receive(pair.from_server, 1), Bytes{ 1 });
}

TEST(Streams, DifferentModesDoNotFit) {
  Pair pair;
  ASSERT_EQ(pair.client.endpoint.open(pair.from_client, 1, Qos::ReliableOrdered), OpenResult::Ok);
  ASSERT_EQ(pair.server.endpoint.open(pair.from_server, 1, Qos::Unreliable), OpenResult::Ok);
  EXPECT_EQ(pair.client.wait<StreamEnded>().end, End::QosMismatch);
  EXPECT_EQ(pair.server.wait<StreamEnded>().end, End::QosMismatch);
}

TEST(Streams, WithoutAnAnswerTheOpenIsGivenUp) {
  Side client(quick()), server;
  client.endpoint.connect(server.endpoint.address());
  const auto from_client = client.wait<Connected>().connection;
  ASSERT_EQ(client.endpoint.open(from_client, 1, Qos::ReliableOrdered), OpenResult::Ok);
  const auto asked = server.wait<StreamAsked>();
  EXPECT_EQ(client.wait<StreamEnded>().end, End::Timeout);
  EXPECT_EQ(server.wait<StreamWithdrawn>().stream, 1);
  EXPECT_EQ(server.endpoint.accept(asked.connection, 1), OpenResult::NothingWaits);
}

TEST(Streams, CloseDeliversEverythingAndResetDoesNotWait) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  ASSERT_NO_FATAL_FAILURE(pair.open(2, Qos::ReliableOrdered));
  for (uint8_t i = 0; i < 50; ++i) {
    pair.client.send(pair.from_client, 1, Bytes(3000, i));
  }
  pair.client.endpoint.close_stream(pair.from_client, 1);
  EXPECT_EQ(pair.client.endpoint.send(pair.from_client, 1, Bytes{ 1 }), SendResult::Closed);
  for (uint8_t i = 0; i < 50; ++i) {
    ASSERT_EQ(pair.server.receive(pair.from_server, 1), Bytes(3000, i));
  }
  const auto closed = pair.client.wait<StreamEnded>();
  EXPECT_EQ(closed.end, End::Closed);
  EXPECT_EQ(closed.unconfirmed, 0u);
  EXPECT_EQ(pair.server.wait<StreamEnded>().end, End::Closed);

  pair.client.endpoint.reset_stream(pair.from_client, 2);
  EXPECT_EQ(pair.client.wait<StreamEnded>().end, End::Reset);
  const auto reset = pair.server.wait<StreamEnded>();
  EXPECT_EQ(reset.end, End::PeerReset);
  EXPECT_TRUE(reset.reason.has_value());
  // The connection does not care
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
}

TEST(Endpoints, ASocketThatCannotBeOpenedIsReported) {
  Side first;
  try {
    Endpoint second(first.endpoint.address());
    FAIL() << "the port is in use";
  } catch (const std::runtime_error & e) {
    EXPECT_NE(std::string(e.what()).find("in use"), std::string::npos) << e.what();
  }
}

TEST(Endpoints, ThePortIsFreeAfterTheEnd) {
  std::optional<Side> side(std::in_place);
  const auto address = side->endpoint.address();
  side->endpoint.shutdown();
  Side other(Config(), address.to_string());
  EXPECT_FALSE(side->endpoint.next());
  EXPECT_TRUE(side->endpoint.has_ended());
  EXPECT_EQ(side->endpoint.error(), std::nullopt);
  // Every call still has an answer
  side->endpoint.shutdown();
  side->endpoint.connect(address);
  EXPECT_FALSE(side->wait<ConnectFailed>().reason);
  EXPECT_EQ(side->endpoint.open(ConnectionId(1), 1, Qos::Unreliable), OpenResult::NotConnected);
}

TEST(Endpoints, ShutdownWakesEveryThreadThatWaits) {
  Side side;
  std::vector<std::thread> threads;
  for (int i = 0; i < 3; ++i) {
    threads.emplace_back([&] { EXPECT_FALSE(side.endpoint.next()); });
  }
  std::this_thread::sleep_for(50ms);
  side.endpoint.shutdown();
  for (auto & thread : threads) {
    thread.join();
  }
}

TEST(Endpoints, TheDescriptorTellsWhenToLook) {
  Pair pair;
  ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
  auto & endpoint = pair.server.endpoint;
  const auto is_readable = [&](std::chrono::milliseconds timeout) {
    pollfd fd{ endpoint.fd(), POLLIN, 0 };
    return ::poll(&fd, 1, static_cast<int>(timeout.count())) == 1;
  };
  while (endpoint.next_for(0ms)) { }
  EXPECT_FALSE(is_readable(300ms)) << "nothing happens on an idle connection";
  EXPECT_FALSE(endpoint.has_ended());
  pair.client.send(pair.from_client, 1, Bytes{ 1 });
  EXPECT_TRUE(is_readable(5s));
  EXPECT_TRUE(is_readable(0ms)) << "until somebody looked";
  const auto event = endpoint.next_for(0ms);
  ASSERT_TRUE(event && std::holds_alternative<Readable>(*event));
  EXPECT_FALSE(endpoint.next_for(0ms));
  EXPECT_FALSE(is_readable(0ms));
  // Two events, and only one is taken
  pair.client.endpoint.abort(pair.from_client);
  EXPECT_TRUE(is_readable(5s));
  EXPECT_TRUE(endpoint.next_for(1s));
  EXPECT_TRUE(is_readable(0ms));
  EXPECT_TRUE(endpoint.next_for(1s));
  EXPECT_FALSE(endpoint.next_for(0ms));
  endpoint.shutdown();
  EXPECT_TRUE(is_readable(0ms));
  EXPECT_FALSE(endpoint.next());
  EXPECT_TRUE(is_readable(0ms));
}

// Every step of a connection can be the last one of the program
TEST(Endpoints, AnEndAtAnyMomentLeavesNothing) {
  for (int step = 0; step < 6; ++step) {
    for (int round = 0; round < 10; ++round) {
      Side client(quick());
      std::optional<Side> server(std::in_place, quick());
      client.endpoint.connect(server->endpoint.address());
      if (step == 0) {
        continue;
      }
      const auto from_client = client.wait<Connected>().connection;
      if (step == 1) {
        continue;
      }
      const auto from_server = server->wait<Connected>().connection;
      ASSERT_EQ(client.endpoint.open(from_client, 1, Qos::ReliableOrdered), OpenResult::Ok);
      if (step == 2) {
        continue;
      }
      server->wait<StreamAsked>();
      ASSERT_EQ(server->endpoint.accept(from_server, 1), OpenResult::Ok);
      client.wait<StreamOpened>();
      ASSERT_EQ(client.endpoint.send(from_client, 1, Bytes(100'000, 1)), SendResult::Ok);
      if (step == 3) {
        continue;
      }
      server->wait<Readable>();
      const auto message = server->endpoint.recv(from_server, 1);
      if (step == 4) {
        continue;
      }
      server.reset();
      ASSERT_TRUE(message);
      EXPECT_EQ(Bytes(message->begin(), message->end()), Bytes(100'000, 1)) << "a message outlives its endpoint";
    }
  }
}

TEST(Endpoints, ShutdownWhileOtherThreadsUseIt) {
  for (int round = 0; round < 20; ++round) {
    Pair pair;
    ASSERT_NO_FATAL_FAILURE(pair.open(1, Qos::ReliableOrdered));
    std::thread sender([&] {
      while (pair.client.endpoint.send(pair.from_client, 1, Bytes(2000, 1)) != SendResult::Closed) { }
    });
    std::thread events([&] {
      while (pair.client.endpoint.next()) { }
    });
    std::thread reader([&] {
      while (auto event = pair.server.endpoint.next()) {
        while (pair.server.endpoint.recv(pair.from_server, 1)) { }
        if (std::holds_alternative<ConnectionEnded>(*event)) {
          break;
        }
      }
    });
    std::this_thread::sleep_for(2ms);
    pair.client.endpoint.shutdown();
    sender.join();
    events.join();
    reader.join();
  }
}
