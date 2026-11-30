// macrdp-vhid: long-running helper that turns a small binary protocol on
// stdin into Karabiner DriverKit virtual keyboard and mouse reports
// (pqrs-org/Karabiner-DriverKit-VirtualHIDDevice, public domain). macrdp's
// login-window mode starts it as a child process; the protocol is described
// in src/login_window/hid/protocol.rs. Runs as root and needs the Karabiner
// daemon running. Build with ./build.sh.
//
// stdout carries only protocol status lines. Logs go to stderr and never
// contain key contents, only counts.

#include <algorithm>
#include <atomic>
#include <cerrno>
#include <chrono>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <ctime>
#include <memory>
#include <mutex>
#include <optional>
#include <poll.h>
#include <pqrs/karabiner/driverkit/virtual_hid_device_driver.hpp>
#include <pqrs/karabiner/driverkit/virtual_hid_device_service.hpp>
#include <pqrs/osx/autorelease_pool.hpp>
#include <pthread.h>
#include <signal.h>
#include <string>
#include <thread>
#include <unistd.h>

namespace hid = pqrs::karabiner::driverkit::virtual_hid_device_driver::hid_report;
namespace svc = pqrs::karabiner::driverkit::virtual_hid_device_service;

namespace {
// Message types (first byte of every message). Keep in sync with
// src/login_window/hid/protocol.rs.
constexpr uint8_t msg_keyboard = 0x01;  // + modifiers u8 + 32 x u16 LE usages
constexpr uint8_t msg_pointing = 0x02;  // + buttons u32 LE + x, y, vwheel, hwheel i8
constexpr uint8_t msg_reset = 0x03;     // release everything
constexpr uint8_t msg_delay = 0x04;     // + milliseconds u8
constexpr uint8_t msg_flush_end = 0x06; // + id u32 LE: ends a SIGUSR1 flush
// 2: handles SIGTERM and SIGUSR1 and knows flush-end. macrdp signals only a
// helper whose hello says 2 or more.
constexpr int protocol_version = 2;
constexpr size_t keyboard_slots = 32;

std::atomic<bool> connected{false};
std::atomic<bool> keyboard_ready{false};
std::atomic<bool> pointing_ready{false};
std::atomic<bool> connect_failure_logged{false};
// Failed connects in a row; daemon-unreachable is reported at the third
// (the client retries every second), so a daemon that is just starting
// doesn't raise it.
std::atomic<int> connect_failures{0};
constexpr int failures_before_report = 3;
std::mutex stdout_mutex;

// Set by SIGTERM (macrdp's hand-off): stop at once, drop the input still in
// stdin, release everything and exit. A lock-free atomic is safe to set from
// a signal handler.
std::atomic<bool> terminating{false};
static_assert(std::atomic<bool>::is_always_lock_free);

// Longest the main thread goes without looking at terminating.
constexpr int check_ms = 10;

void on_sigterm(int) { terminating = true; }

// Set by SIGUSR1 (macrdp: a connection ended): skip what is in stdin, without
// posting or sleeping (resets included), up to a flush-end message with an id
// newer than the last one honored. macrdp writes that flush-end right before
// the reset of the disconnect.
std::atomic<bool> flushing{false};

void on_sigusr1(int) { flushing = true; }

uint64_t keyboard_reports = 0;
uint64_t pointing_reports = 0;
uint64_t resets = 0;

void log_line(const std::string& text) {
  std::fprintf(stderr, "%ld macrdp-vhid: %s\n", static_cast<long>(std::time(nullptr)), text.c_str());
  std::fflush(stderr);
}

// One status line on stdout. Called from the main thread at start and from
// the dispatcher thread on device state changes, hence the lock.
void emit_status() {
  bool kb = keyboard_ready;
  bool pt = pointing_ready;
  std::string line = std::string(kb && pt ? "ready" : "not-ready") +
                     " keyboard=" + (kb ? "1" : "0") + " pointing=" + (pt ? "1" : "0") + "\n";
  std::lock_guard<std::mutex> guard(stdout_mutex);
  std::fputs(line.c_str(), stdout);
  std::fflush(stdout);
}

// One status-protocol line other than the status line.
void emit_line(const char* line) {
  std::lock_guard<std::mutex> guard(stdout_mutex);
  std::fputs(line, stdout);
  std::fputc('\n', stdout);
  std::fflush(stdout);
}

// Reads exactly len bytes. False on EOF, a read error or SIGTERM. Waits in
// poll() with a short timeout, so a SIGTERM that lands just before a wait is
// still seen within check_ms.
bool read_exact(uint8_t* buf, size_t len) {
  size_t done = 0;
  while (done < len) {
    if (terminating) {
      return false;
    }
    struct pollfd pfd = {STDIN_FILENO, POLLIN, 0};
    int ready = poll(&pfd, 1, check_ms);
    if (ready == 0 || (ready < 0 && errno == EINTR)) {
      continue;
    }
    if (ready < 0) {
      return false;
    }
    ssize_t n = read(STDIN_FILENO, buf + done, len - done);
    if (n == 0) {
      return false;
    }
    if (n < 0) {
      if (errno == EINTR) {
        continue;
      }
      return false;
    }
    done += static_cast<size_t>(n);
  }
  return true;
}

// Sleeps ms in slices, returning early on SIGTERM or SIGUSR1 (sleep_for
// itself resumes after a signal).
void sleep_ms(int ms) {
  auto end = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
  while (!terminating && !flushing) {
    auto left = end - std::chrono::steady_clock::now();
    if (left <= std::chrono::steady_clock::duration::zero()) {
      return;
    }
    std::this_thread::sleep_for(std::min<std::chrono::steady_clock::duration>(
        left, std::chrono::milliseconds(check_ms)));
  }
}

uint8_t clamp_i8(uint8_t raw_byte) {
  int8_t value = static_cast<int8_t>(raw_byte);
  // The Karabiner pointing device's range is -127..127.
  return static_cast<uint8_t>(std::max<int8_t>(value, -127));
}

void post_keyboard(svc::client& client, const uint8_t* body) {
  hid::keyboard_input report;
  uint8_t modifiers = body[0];
  for (int bit = 0; bit < 8; ++bit) {
    if (modifiers & (1u << bit)) {
      report.modifiers.insert(static_cast<hid::modifier>(1u << bit));
    }
  }
  for (size_t i = 0; i < keyboard_slots; ++i) {
    uint16_t usage = static_cast<uint16_t>(body[1 + i * 2] | (body[2 + i * 2] << 8));
    if (usage != 0) {
      report.keys.insert(usage);
    }
  }
  client.async_post_report(report);
  ++keyboard_reports;
}

void post_pointing(svc::client& client, const uint8_t* body) {
  hid::pointing_input report;
  uint32_t buttons = static_cast<uint32_t>(body[0]) | (static_cast<uint32_t>(body[1]) << 8) |
                       (static_cast<uint32_t>(body[2]) << 16) | (static_cast<uint32_t>(body[3]) << 24);
  for (int bit = 0; bit < 32; ++bit) {
    if (buttons & (1u << bit)) {
      report.buttons.insert(static_cast<uint8_t>(bit + 1));
    }
  }
  report.x = clamp_i8(body[4]);
  report.y = clamp_i8(body[5]);
  report.vertical_wheel = clamp_i8(body[6]);
  report.horizontal_wheel = clamp_i8(body[7]);
  client.async_post_report(report);
  ++pointing_reports;
}

void release_all(svc::client& client) {
  client.async_post_report(hid::keyboard_input{});
  client.async_post_report(hid::pointing_input{});
  ++resets;
}

std::string counts() {
  return "keyboard_reports=" + std::to_string(keyboard_reports) +
         " pointing_reports=" + std::to_string(pointing_reports) + " resets=" + std::to_string(resets);
}
} // namespace

int main() {
  // A parent that went away must not kill us mid-write; stdin EOF ends us.
  std::signal(SIGPIPE, SIG_IGN);
  // SIGTERM only sets a flag (no SA_RESTART, so a blocking call returns
  // EINTR). It is blocked while the Karabiner threads are created, so they
  // inherit the block and the signal always lands on this thread.
  // SIGUSR1 likewise sets the flush flag.
  struct sigaction action = {};
  action.sa_handler = on_sigterm;
  sigemptyset(&action.sa_mask);
  sigaction(SIGTERM, &action, nullptr);
  action.sa_handler = on_sigusr1;
  sigaction(SIGUSR1, &action, nullptr);
  sigset_t term_set;
  sigemptyset(&term_set);
  sigaddset(&term_set, SIGTERM);
  sigaddset(&term_set, SIGUSR1);
  pthread_sigmask(SIG_BLOCK, &term_set, nullptr);
  log_line("start protocol=" + std::to_string(protocol_version) + " uid=" + std::to_string(getuid()));
  {
    std::lock_guard<std::mutex> guard(stdout_mutex);
    std::printf("hello macrdp-vhid protocol=%d\n", protocol_version);
    std::fflush(stdout);
  }
  emit_status();

  pqrs::dispatcher::extra::initialize_shared_dispatcher(pqrs::osx::autorelease_pool::execute_with_autorelease_pool);
  auto client = std::make_unique<svc::client>();
  // Slots run on the dispatcher thread; capture the raw pointer, because
  // reset() nulls the unique_ptr before ~client() detaches the slots.
  auto* raw = client.get();

  auto initialize = [raw] {
    svc::virtual_hid_keyboard_parameters parameters;
    parameters.set_country_code(pqrs::hid::country_code::us);
    raw->async_virtual_hid_keyboard_initialize(parameters);
    raw->async_virtual_hid_pointing_initialize();
  };

  client->warning_reported.connect([](auto&& message) { log_line("warning: " + message); });
  client->connected.connect([initialize] {
    log_line("connected to daemon");
    connected = true;
    connect_failure_logged = false;
    connect_failures = 0;
    initialize();
  });
  client->connect_failed.connect([](auto&& error) {
    // The client retries every second; log only the first failure in a row.
    connected = false;
    if (!connect_failure_logged.exchange(true)) {
      log_line("connect_failed (is the Karabiner daemon running?): " + error.message());
    }
    if (++connect_failures == failures_before_report) {
      // macrdp logs an error naming the daemon job and how to restore it.
      emit_line("daemon-unreachable");
    }
  });
  client->closed.connect([] {
    connected = false;
    log_line("closed");
  });
  client->error_occurred.connect([](auto&& error) { log_line("error: " + error.message()); });
  // Ask for the devices again whenever the driver side comes (back) up or a
  // device drops while the daemon is connected; initialize is a no-op once
  // the device is ready. No timer: these signals are what change readiness.
  auto reinitialize = [initialize] {
    if (connected) {
      initialize();
    }
  };
  client->driver_activated.connect([reinitialize](auto&& flag) {
    static std::optional<bool> previous;
    if (previous != flag) {
      log_line(std::string("driver_activated=") + (flag ? "true" : "false"));
      previous = flag;
      if (flag) { reinitialize(); }
    }
  });
  client->driver_connected.connect([reinitialize](auto&& flag) {
    static std::optional<bool> previous;
    if (previous != flag) {
      log_line(std::string("driver_connected=") + (flag ? "true" : "false"));
      previous = flag;
      if (flag) { reinitialize(); }
    }
  });
  client->driver_version_mismatched.connect([](auto&& flag) {
    static std::optional<bool> previous;
    if (previous != flag) { log_line(std::string("driver_version_mismatched=") + (flag ? "true" : "false")); previous = flag; }
  });
  client->virtual_hid_keyboard_ready.connect([reinitialize](auto&& flag) {
    if (keyboard_ready.exchange(flag) != flag) {
      log_line(std::string("virtual keyboard ready=") + (flag ? "true" : "false"));
      emit_status();
      if (!flag) { reinitialize(); }
    }
  });
  client->virtual_hid_pointing_ready.connect([reinitialize](auto&& flag) {
    if (pointing_ready.exchange(flag) != flag) {
      log_line(std::string("virtual mouse ready=") + (flag ? "true" : "false"));
      emit_status();
      if (!flag) { reinitialize(); }
    }
  });
  client->async_start();
  // Every helper thread exists now (the dispatcher's, and those it starts
  // inherit its mask); let SIGTERM in on this one.
  pthread_sigmask(SIG_UNBLOCK, &term_set, nullptr);

  int exit_code = 0;
  uint8_t type = 0;
  uint8_t body[1 + keyboard_slots * 2];
  uint64_t flushed = 0;
  uint32_t last_flush_id = 0;
  while (read_exact(&type, 1)) {
    bool ok = true;
    if (type == msg_flush_end) {
      if (!read_exact(body, 4)) {
        break;
      }
      uint32_t id = static_cast<uint32_t>(body[0]) | (static_cast<uint32_t>(body[1]) << 8) |
                      (static_cast<uint32_t>(body[2]) << 16) |
                      (static_cast<uint32_t>(body[3]) << 24);
      // Only a newer id ends a flush: an older flush-end still in the pipe
      // belongs to an earlier disconnect.
      if (flushing && id != last_flush_id) {
        flushing = false;
        last_flush_id = id;
        log_line("connection ended: skipped " + std::to_string(flushed) + " queued messages (flush " +
              std::to_string(id) + ")");
        flushed = 0;
        release_all(*client);
      }
      continue;
    }
    if (flushing) {
      // Read each message whole (to stay in frame) and drop it, resets
      // included (a resync's reset is not the end of this flush).
      size_t len = type == msg_keyboard ? 1 + keyboard_slots * 2
                     : type == msg_pointing ? 8
                     : type == msg_delay    ? 1
                                                : 0;
      if (len > 0 && !read_exact(body, len)) {
        break;
      }
      if (type == msg_keyboard || type == msg_pointing || type == msg_delay ||
          type == msg_reset) {
        ++flushed;
        continue;
      }
      // Unknown type: fall through to the protocol error below.
    }
    switch (type) {
      case msg_keyboard:
        ok = read_exact(body, 1 + keyboard_slots * 2);
        if (ok) {
          post_keyboard(*client, body);
        }
        break;
      case msg_pointing:
        ok = read_exact(body, 8);
        if (ok) {
          post_pointing(*client, body);
        }
        break;
      case msg_reset:
        release_all(*client);
        break;
      case msg_delay:
        ok = read_exact(body, 1);
        if (ok) {
          sleep_ms(body[0]);
        }
        break;
      default:
        // The stream can't be re-framed; macrdp restarts the helper.
        log_line("protocol error: unknown message type, exiting");
        exit_code = 2;
        break;
    }
    if (!ok || exit_code != 0) {
      break;
    }
  }

  // EOF (macrdp closed stdin or went away), SIGTERM, a short read or a
  // protocol error: release everything before leaving. On SIGTERM whatever
  // is still in stdin is never read, so it is discarded.
  if (terminating) {
    log_line("SIGTERM: queued input discarded");
  }
  release_all(*client);
  // Let queued reports reach the daemon before the client detaches.
  std::this_thread::sleep_for(std::chrono::milliseconds(300));
  client = nullptr;
  pqrs::dispatcher::extra::terminate_shared_dispatcher();
  log_line("exit code=" + std::to_string(exit_code) + " " + counts());
  return exit_code;
}
