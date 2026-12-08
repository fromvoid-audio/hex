// Shared bounded little-endian wire writer/reader primitives for controlled
// offline VST3 and CLAP protocol fixtures.
#pragma once
#include <cstdint>
#include <cstring>
#include <stdexcept>
#include <string>
#include <vector>

namespace Controlled {
  inline void check(bool value, const char* reason) {
    if (!value) throw std::runtime_error(reason);
  }

  struct Writer {
    std::vector<uint8_t> b;
    void u(uint64_t v, unsigned n) {
      constexpr size_t kMaxBytes = 1024 * 1024;
      check(n <= 8, "writer width");
      check(b.size() <= kMaxBytes && size_t(n) <= kMaxBytes - b.size(), "writer capacity");
      for (unsigned i = 0; i < n; ++i) b.push_back(uint8_t(v >> (8 * i)));
    }
    void raw(const void* p, size_t n) {
      constexpr size_t kMaxBytes = 1024 * 1024;
      check(b.size() <= kMaxBytes && n <= kMaxBytes - b.size(), "writer capacity");
      auto q = static_cast<const uint8_t*>(p);
      if (n) b.insert(b.end(), q, q + n);
    }
    void blob(const std::vector<uint8_t>& a) {
      u(a.size(), 4);
      raw(a.data(), a.size());
    }
    void text(const std::string& s) {
      check(s.size() <= 512, "text capacity");
      u(s.size(), 4);
      raw(s.data(), s.size());
    }
    void f64(double v) {
      uint64_t bits;
      std::memcpy(&bits, &v, 8);
      u(bits, 8);
    }
    void f32(float v) {
      uint32_t bits;
      std::memcpy(&bits, &v, 4);
      u(bits, 4);
    }
  };

  struct Reader {
    const std::vector<uint8_t>& b;
    size_t at = 0;
    uint64_t u(unsigned n) {
      check(n <= 8 && at <= b.size() && n <= b.size() - at, "truncated wire");
      uint64_t v = 0;
      for (unsigned i = 0; i < n; ++i) v |= uint64_t(b[at++]) << (8 * i);
      return v;
    }
    std::vector<uint8_t> bytes(size_t n) {
      check(at <= b.size() && n <= b.size() - at, "truncated wire");
      auto a = std::vector<uint8_t>(b.begin() + at, b.begin() + at + n);
      at += n;
      return a;
    }
    std::vector<uint8_t> blob(size_t cap) {
      auto n = u(4);
      check(n <= cap, "blob capacity");
      return bytes(size_t(n));
    }
    double f64() {
      uint64_t bits = u(8);
      double v;
      std::memcpy(&v, &bits, 8);
      return v;
    }
    float f32() {
      uint32_t bits = uint32_t(u(4));
      float v;
      std::memcpy(&v, &bits, 4);
      return v;
    }
  };
}
