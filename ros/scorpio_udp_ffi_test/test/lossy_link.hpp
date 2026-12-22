#pragma once

#include <arpa/inet.h>
#include <netinet/in.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <map>
#include <mutex>
#include <random>
#include <stdexcept>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include <scorpio_udp_ffi/scorpio_udp.hpp>

/* A program between one client and a server that loses, repeats and delays datagrams. The client connects to address(). */
class LossyLink {
public:
  struct Faults {
    double loss = 0;
    double repeat = 0;
    /* Each datagram is late by a random part of this, so they pass each other. */
    std::chrono::microseconds jitter{ 0 };
  };

  LossyLink(const scorpio_udp::Address & server, Faults faults) : _faults(faults), _server(to_system(server)) {
    if (_front < 0 || _back < 0) {
      throw std::runtime_error("no socket for the link");
    }
    _thread = std::thread([this] { run(); });
  }

  ~LossyLink() {
    _stop = true;
    _thread.join();
    ::close(_front);
    ::close(_back);
  }

  LossyLink(const LossyLink &) = delete;
  LossyLink & operator=(const LossyLink &) = delete;

  scorpio_udp::Address address() const {
    sockaddr_in address{ };
    socklen_t size = sizeof(address);
    ::getsockname(_front, reinterpret_cast<sockaddr *>(&address), &size);
    return "127.0.0.1:" + std::to_string(ntohs(address.sin_port));
  }

  void set(Faults faults) {
    std::lock_guard lock(_mutex);
    _faults = faults;
  }

  uint64_t lost() const { return _lost; }

private:
  using Clock = std::chrono::steady_clock;

  struct Late {
    bool to_server;
    std::vector<uint8_t> bytes;
  };

  static sockaddr_in to_system(const scorpio_udp::Address & address) {
    sockaddr_in result{ };
    result.sin_family = AF_INET;
    std::memcpy(&result.sin_addr, address.raw().ip, 4);
    result.sin_port = htons(address.port());
    return result;
  }

  static int open_socket() {
    const int fd = ::socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    const int size = 4 << 20;
    ::setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &size, sizeof(size));
    const auto address = to_system("127.0.0.1:0");
    if (::bind(fd, reinterpret_cast<const sockaddr *>(&address), sizeof(address)) != 0) {
      ::close(fd);
      return -1;
    }
    return fd;
  }

  void run() {
    std::array<uint8_t, 2048> buffer;
    while (!_stop) {
      int timeout = 20;
      if (!_late.empty()) {
        const auto left = std::chrono::ceil<std::chrono::milliseconds>(_late.begin()->first - Clock::now());
        timeout = static_cast<int>(std::clamp<int64_t>(left.count(), 0, timeout));
      }
      std::array<pollfd, 2> fds{ { { _front, POLLIN, 0 }, { _back, POLLIN, 0 } } };
      ::poll(fds.data(), fds.size(), timeout);
      for (const bool to_server : { true, false }) {
        sockaddr_in from{ };
        socklen_t from_size = sizeof(from);
        // Not without end, or what is late gets later.
        for (int i = 0; i < 64; ++i) {
          const auto size = ::recvfrom(
            to_server ? _front : _back, buffer.data(), buffer.size(), 0, reinterpret_cast<sockaddr *>(&from), &from_size);
          if (size < 0) {
            break;
          }
          if (to_server) {
            _client = from;
          }
          take(to_server, { buffer.begin(), buffer.begin() + size });
        }
      }
      while (!_late.empty() && _late.begin()->first <= Clock::now()) {
        const auto & late = _late.begin()->second;
        const auto & to = late.to_server ? _server : _client;
        ::sendto(
          late.to_server ? _back : _front, late.bytes.data(), late.bytes.size(), 0,
          reinterpret_cast<const sockaddr *>(&to), sizeof(to));
        _late.erase(_late.begin());
      }
    }
  }

  void take(bool to_server, const std::vector<uint8_t> & bytes) {
    std::lock_guard lock(_mutex);
    std::uniform_real_distribution<double> share(0, 1);
    if (share(_random) < _faults.loss) {
      ++_lost;
      return;
    }
    for (int copies = share(_random) < _faults.repeat ? 2 : 1; copies > 0; --copies) {
      const auto delay = std::chrono::duration_cast<Clock::duration>(_faults.jitter * share(_random));
      _late.emplace(Clock::now() + delay, Late{ to_server, bytes });
    }
  }

  std::mutex _mutex;
  Faults _faults;
  std::mt19937 _random{ 1 };
  const int _front = open_socket();
  const int _back = open_socket();
  const sockaddr_in _server;
  sockaddr_in _client{ };
  std::multimap<Clock::time_point, Late> _late;
  std::atomic<uint64_t> _lost{ 0 };
  std::atomic<bool> _stop{ false };
  std::thread _thread;
};
