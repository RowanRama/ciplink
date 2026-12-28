// ciplink.hpp - header-only C++17 RAII wrapper over the ciplink C ABI (ciplink.h).
// Documentation: https://rowanrama.github.io/ciplink/
//
//   ciplink::Logix plc("192.168.1.10/0");
//   plc.open();
//   ciplink::Tag t = plc.read_tag("Counter");
//   if (t) std::cout << t.value.as_int() << "\n";
//   plc.write_tag("Setpoint", 12.5);
//
//   auto pending = plc.read_async({"Counter"});        // std::future, waitable on any thread
//   auto sub = plc.subscribe({"Counter"}, [](const std::vector<ciplink::Tag>& changed) { /* ... */ }, 0.5);
//
// Connection and argument failures throw ciplink::Error; per-tag failures are returned in Tag::error. The first
// constructor checks that the loaded library has this header's ABI version (CIPLINK_ABI_VERSION).
// Callbacks (subscriptions, on_connection) run on the driver's callback thread, one at a time: keep them short.
// They may call the driver, but an exception thrown from one is swallowed (it must not cross the C ABI).
// Values follow the C ABI's JSON forms (see ciplink.h): integers are int64_t (uint64_t above INT64_MAX),
// REAL/LREAL are double, raw bytes are ciplink::Bytes, arrays and structures nest.
#ifndef CIPLINK_HPP
#define CIPLINK_HPP

#include "ciplink.h"

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <functional>
#include <future>
#include <limits>
#include <memory>
#include <mutex>
#include <optional>
#include <stdexcept>
#include <string>
#include <utility>
#include <variant>
#include <vector>

namespace ciplink {

// ---------------------------------------------------------------------------------------------- errors

/// A failed call: the status code and the library's message.
class Error : public std::runtime_error {
public:
    Error(CiplinkStatus status, const std::string& message) : std::runtime_error(message), status_(status) {}
    CiplinkStatus status() const noexcept { return status_; }

private:
    CiplinkStatus status_;
};

namespace detail {

/// Owns a string returned by the library.
inline std::string take(char* s) {
    if (!s) return std::string();
    std::string out(s);
    ciplink_string_free(s);
    return out;
}

inline void check(CiplinkStatus st) {
    if (st != CIPLINK_STATUS_OK) {
        // the thread's error is always the one of this call, even when a handle is shared by threads
        throw Error(st, take(ciplink_last_error(nullptr)));
    }
}

/// Throws ciplink::Error (Unsupported) unless the library's ABI version is the one this header was written for.
inline void check_abi(uint32_t library, uint32_t expected = CIPLINK_ABI_VERSION) {
    if (library != expected) {
        throw Error(CIPLINK_STATUS_UNSUPPORTED, "ciplink.dll ABI " + std::to_string(library) + ", wrapper expects " +
                                                    std::to_string(expected));
    }
}

/// check_abi with the loaded library, once per process (again after a failure); called before the first call that
/// makes a handle.
inline void ensure_abi() {
    static const bool checked = (check_abi(ciplink_abi_version()), true);
    (void)checked;
}

}  // namespace detail

// ---------------------------------------------------------------------------------------------- values

struct Value;
/// Raw bytes (BYTE strings, generic message data).
struct Bytes {
    std::vector<uint8_t> data;
    bool operator==(const Bytes& o) const { return data == o.data; }
};
using Array = std::vector<Value>;
/// Structure members in order.
using Struct = std::vector<std::pair<std::string, Value>>;

/// A tag value; monostate is JSON null (no value).
struct Value {
    using Variant = std::variant<std::monostate, bool, int64_t, uint64_t, double, std::string, Bytes, Array, Struct>;
    Variant v;

    Value() = default;
    Value(bool b) : v(b) {}
    Value(int i) : v(int64_t(i)) {}
    Value(long i) : v(int64_t(i)) {}
    Value(long long i) : v(int64_t(i)) {}
    Value(unsigned i) : v(int64_t(i)) {}
    Value(unsigned long i) : v(unsigned_(i)) {}
    Value(unsigned long long i) : v(unsigned_(i)) {}
    Value(double d) : v(d) {}
    Value(float d) : v(double(d)) {}
    /// A char is a one-character string (for a CHAR tag), not its code; int8_t / uint8_t stay integers.
    Value(char c) : v(std::string(1, c)) {}
    Value(const char* s) : v(std::string(s)) {}
    Value(std::string s) : v(std::move(s)) {}
    Value(Bytes b) : v(std::move(b)) {}
    Value(Array a) : v(std::move(a)) {}
    Value(Struct s) : v(std::move(s)) {}

    /// Unsigned numbers are int64_t when they fit, like parsed JSON, so equal values compare equal.
    static Variant unsigned_(unsigned long long u) {
        if (u <= uint64_t(std::numeric_limits<int64_t>::max())) return int64_t(u);
        return uint64_t(u);
    }

    bool is_null() const { return std::holds_alternative<std::monostate>(v); }
    template <class T> bool is() const { return std::holds_alternative<T>(v); }
    template <class T> const T& get() const { return std::get<T>(v); }

    bool as_bool() const { return get<bool>(); }
    /// An integer value (throws std::bad_variant_access for others, std::overflow_error above INT64_MAX).
    int64_t as_int() const {
        if (auto u = std::get_if<uint64_t>(&v)) {
            if (*u > uint64_t(std::numeric_limits<int64_t>::max())) throw std::overflow_error("value above INT64_MAX");
            return int64_t(*u);
        }
        return get<int64_t>();
    }
    uint64_t as_uint() const {
        if (auto i = std::get_if<int64_t>(&v)) return uint64_t(*i);
        return get<uint64_t>();
    }
    /// A number as double (integers convert).
    double as_double() const {
        if (auto i = std::get_if<int64_t>(&v)) return double(*i);
        if (auto u = std::get_if<uint64_t>(&v)) return double(*u);
        return get<double>();
    }
    const std::string& as_string() const { return get<std::string>(); }
    const Array& as_array() const { return get<Array>(); }
    const Struct& as_struct() const { return get<Struct>(); }
    /// A structure member or object key; throws std::out_of_range if missing.
    const Value& operator[](const std::string& key) const {
        for (auto& kv : as_struct())
            if (kv.first == key) return kv.second;
        throw std::out_of_range("no member " + key);
    }
    const Value& operator[](size_t i) const { return as_array().at(i); }

    bool operator==(const Value& o) const { return v == o.v; }
    bool operator!=(const Value& o) const { return !(v == o.v); }
};

// ---------------------------------------------------------------------------------------------- JSON

namespace detail {

inline void write_string(const std::string& s, std::string& out) {
    out += '"';
    for (unsigned char c : s) {
        switch (c) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (c < 0x20) {
                    char buf[8];
                    std::snprintf(buf, sizeof buf, "\\u%04x", c);
                    out += buf;
                } else {
                    out += char(c);
                }
        }
    }
    out += '"';
}

inline void write_json(const Value& value, std::string& out) {
    struct V {
        std::string& out;
        void operator()(std::monostate) { out += "null"; }
        void operator()(bool b) { out += b ? "true" : "false"; }
        void operator()(int64_t i) { out += std::to_string(i); }
        void operator()(uint64_t u) { out += std::to_string(u); }
        void operator()(double d) {
            if (std::isnan(d)) { out += "{\"$float\":\"NaN\"}"; return; }
            if (std::isinf(d)) { out += d > 0 ? "{\"$float\":\"Infinity\"}" : "{\"$float\":\"-Infinity\"}"; return; }
            char buf[32];
            std::snprintf(buf, sizeof buf, "%.17g", d);
            out += buf;
            if (!std::strpbrk(buf, ".eE")) out += ".0";
        }
        void operator()(const std::string& s) { write_string(s, out); }
        void operator()(const Bytes& b) {
            static const char* hex = "0123456789abcdef";
            out += "{\"$bytes\":\"";
            for (uint8_t c : b.data) { out += hex[c >> 4]; out += hex[c & 15]; }
            out += "\"}";
        }
        void operator()(const Array& a) {
            out += '[';
            for (size_t i = 0; i < a.size(); ++i) { if (i) out += ','; write_json(a[i], out); }
            out += ']';
        }
        void operator()(const Struct& s) {
            out += '{';
            for (size_t i = 0; i < s.size(); ++i) {
                if (i) out += ',';
                write_string(s[i].first, out);
                out += ':';
                write_json(s[i].second, out);
            }
            out += '}';
        }
    };
    std::visit(V{out}, value.v);
}

class Parser {
public:
    explicit Parser(const std::string& s) : s_(s) {}

    Value parse() {
        Value v = value();
        ws();
        if (i_ != s_.size()) fail();
        return v;
    }

private:
    const std::string& s_;
    size_t i_ = 0;

    [[noreturn]] void fail() const { throw std::runtime_error("ciplink: bad JSON at offset " + std::to_string(i_)); }
    void ws() { while (i_ < s_.size() && (s_[i_] == ' ' || s_[i_] == '\n' || s_[i_] == '\r' || s_[i_] == '\t')) ++i_; }
    char peek() { ws(); if (i_ >= s_.size()) fail(); return s_[i_]; }
    void expect(char c) { if (peek() != c) fail(); ++i_; }
    bool literal(const char* w) {
        size_t n = std::strlen(w);
        if (s_.compare(i_, n, w) == 0) { i_ += n; return true; }
        return false;
    }

    Value value() {
        char c = peek();
        if (c == '{') return object();
        if (c == '[') {
            ++i_;
            Array a;
            if (peek() == ']') { ++i_; return a; }
            for (;;) {
                a.push_back(value());
                if (peek() == ',') { ++i_; continue; }
                expect(']');
                return a;
            }
        }
        if (c == '"') return string();
        if (literal("true")) return true;
        if (literal("false")) return false;
        if (literal("null")) return Value();
        return number();
    }

    Value object() {
        expect('{');
        Struct s;
        if (peek() == '}') { ++i_; return s; }
        for (;;) {
            if (peek() != '"') fail();
            std::string k = string();
            expect(':');
            s.emplace_back(std::move(k), value());
            if (peek() == ',') { ++i_; continue; }
            expect('}');
            break;
        }
        if (s.size() == 1 && s[0].second.is<std::string>()) {
            const std::string& t = s[0].second.as_string();
            if (s[0].first == "$bytes") {
                Bytes b;
                if (t.size() % 2) fail();
                for (size_t j = 0; j < t.size(); j += 2) b.data.push_back(uint8_t(std::stoul(t.substr(j, 2), nullptr, 16)));
                return b;
            }
            if (s[0].first == "$float") {
                if (t == "NaN") return std::numeric_limits<double>::quiet_NaN();
                if (t == "Infinity") return std::numeric_limits<double>::infinity();
                if (t == "-Infinity") return -std::numeric_limits<double>::infinity();
            }
        }
        return s;
    }

    static void utf8(uint32_t cp, std::string& out) {
        if (cp < 0x80) out += char(cp);
        else if (cp < 0x800) { out += char(0xc0 | (cp >> 6)); out += char(0x80 | (cp & 0x3f)); }
        else if (cp < 0x10000) { out += char(0xe0 | (cp >> 12)); out += char(0x80 | ((cp >> 6) & 0x3f)); out += char(0x80 | (cp & 0x3f)); }
        else { out += char(0xf0 | (cp >> 18)); out += char(0x80 | ((cp >> 12) & 0x3f)); out += char(0x80 | ((cp >> 6) & 0x3f)); out += char(0x80 | (cp & 0x3f)); }
    }

    uint32_t hex4() {
        if (i_ + 4 > s_.size()) fail();
        uint32_t cp = uint32_t(std::stoul(s_.substr(i_, 4), nullptr, 16));
        i_ += 4;
        return cp;
    }

    std::string string() {
        expect('"');
        std::string out;
        while (i_ < s_.size() && s_[i_] != '"') {
            char c = s_[i_++];
            if (c != '\\') { out += c; continue; }
            if (i_ >= s_.size()) fail();
            char e = s_[i_++];
            switch (e) {
                case 'n': out += '\n'; break;
                case 'r': out += '\r'; break;
                case 't': out += '\t'; break;
                case 'b': out += '\b'; break;
                case 'f': out += '\f'; break;
                case 'u': {
                    uint32_t cp = hex4();
                    if (cp >= 0xd800 && cp < 0xdc00 && literal("\\u")) cp = 0x10000 + ((cp - 0xd800) << 10) + (hex4() - 0xdc00);
                    utf8(cp, out);
                    break;
                }
                default: out += e;
            }
        }
        if (i_ >= s_.size()) fail();
        ++i_;
        return out;
    }

    Value number() {
        size_t start = i_;
        bool is_float = false;
        while (i_ < s_.size() && std::strchr("+-0123456789.eE", s_[i_])) {
            if (std::strchr(".eE", s_[i_])) is_float = true;
            ++i_;
        }
        if (start == i_) fail();
        std::string t = s_.substr(start, i_ - start);
        if (is_float) return std::strtod(t.c_str(), nullptr);
        if (t[0] == '-') return int64_t(std::strtoll(t.c_str(), nullptr, 10));
        uint64_t u = std::strtoull(t.c_str(), nullptr, 10);
        if (u <= uint64_t(std::numeric_limits<int64_t>::max())) return int64_t(u);
        return u;
    }
};

}  // namespace detail

/// A value as the C ABI's JSON.
inline std::string to_json(const Value& v) {
    std::string out;
    detail::write_json(v, out);
    return out;
}

/// The C ABI's JSON as a value (objects become Struct).
inline Value parse_json(const std::string& text) { return detail::Parser(text).parse(); }

// ---------------------------------------------------------------------------------------------- results

/// A per-tag failure.
struct TagError {
    std::string message;
    /// not_found, bad_value, bad_request, access, refused, table_changed, comm, device or other.
    std::string kind;
    std::optional<int> status;
    std::optional<int> ext;
    /// The kind of a communication failure (kind "comm") when known: connect, refused, dns, timeout, lost,
    /// not_connected, reconnecting, closed, tls, protocol, queue_full, deadline, cancelled, internal or other.
    std::optional<std::string> comm;
};

/// The result of reading or writing one tag, or of a generic message.
struct Tag {
    std::string tag;
    Value value;
    std::optional<std::string> type;
    std::optional<TagError> error;

    /// True if there is a value and no error.
    explicit operator bool() const { return !value.is_null() && !error; }

    static Tag from(const Value& j) {
        Tag t;
        t.tag = j["tag"].as_string();
        t.value = j["value"];
        if (!j["type"].is_null()) t.type = j["type"].as_string();
        const Value& e = j["error"];
        if (!e.is_null()) {
            TagError err;
            err.message = e["message"].as_string();
            err.kind = e["kind"].as_string();
            if (!e["status"].is_null()) err.status = int(e["status"].as_int());
            if (!e["ext"].is_null()) err.ext = int(e["ext"].as_int());
            for (auto& kv : e.as_struct())
                if (kv.first == "comm" && !kv.second.is_null()) err.comm = kv.second.as_string();
            t.error = std::move(err);
        }
        return t;
    }
};

/// A generic CIP message.
struct Message {
    uint8_t service = 0;
    uint32_t class_code = 0;
    uint32_t instance = 0;
    std::optional<uint32_t> attribute;
    std::vector<uint8_t> request_data;
    bool connected = true;
    bool unconnected_send = false;
    /// Route of the Unconnected Send: nullopt for the driver's path, "" for none, else e.g. "bp/2".
    std::optional<std::string> route_path;
    std::string name = "generic";
};

// ---------------------------------------------------------------------------------------------- sessions

/// Where a driver's link is.
enum class ConnectionState { Closed, Connected, Reconnecting };

/// A change of a driver's link, passed to Driver::on_connection.
struct ConnectionEvent {
    /// "connected", "disconnected" or "reconnecting".
    std::string event;
    /// What failed ("disconnected"), or why the link is still down ("reconnecting": the loss for attempt 1, the
    /// previous attempt's failure after that).
    std::string error;
    /// The kind of that failure when it is a communication failure (see TagError::comm), else empty.
    std::optional<std::string> comm;
    /// The attempt number, from 1 ("reconnecting").
    uint32_t attempt = 0;
    /// The wait before the attempt in seconds ("reconnecting").
    double delay = 0;

    /// The event from the C library's JSON (see CiplinkConnectionCallback).
    static ConnectionEvent from_json(const char* json) {
        ConnectionEvent e;
        Value parsed = parse_json(json);
        for (auto& kv : parsed.as_struct()) {
            if (kv.first == "event") e.event = kv.second.as_string();
            else if (kv.first == "error") e.error = kv.second.as_string();
            else if (kv.first == "comm" && !kv.second.is_null()) e.comm = kv.second.as_string();
            else if (kv.first == "attempt") e.attempt = uint32_t(kv.second.as_int());
            else if (kv.first == "delay") e.delay = kv.second.as_double();
        }
        return e;
    }
};

/// A driver's connection diagnostics (Driver::stats). Times are in seconds; an optional is empty when there is
/// nothing to report yet. Frame counters count what went over the wire (the driver's own Register Session, Forward
/// Open and keep-alive frames included); `errors` counts requests that failed as a whole.
struct SessionStats {
    /// Where the link is now, and for how long it has been there.
    ConnectionState state = ConnectionState::Closed;
    double state_seconds = 0;
    /// Request frames sent and reply frames received.
    uint64_t requests = 0, replies = 0;
    /// Requests that failed as a whole (an error returned, a failed keep-alive or open); per-tag errors do not count.
    /// Modbus: a request that failed on the wire comes back as per-tag errors and shows in timeouts, crc_errors and
    /// bad_frames, not here or in last_error.
    uint64_t errors = 0;
    /// Request frames that got no reply within the socket timeout.
    uint64_t timeouts = 0;
    /// Requests failed without being sent: queue full, past their deadline, made while reconnecting or closing, or made on the session thread.
    uint64_t rejected = 0;
    /// Background reconnects that succeeded, and why the link was last lost.
    uint64_t reconnects = 0;
    std::optional<std::string> last_reconnect_cause;
    /// The last error a request failed with, and when (seconds since 1970 UTC).
    std::optional<std::string> last_error;
    std::optional<double> last_error_time;
    /// Round trip of a request frame (sent to reply received): the last one, the mean and the longest.
    std::optional<double> rtt_last, rtt_avg, rtt_max;
    /// Requests waiting in the queue now, and how long the oldest has waited.
    uint64_t queue_depth = 0;
    std::optional<double> oldest_queued;
    /// Bytes of the frames sent and received (S7comm-plus: the PDUs inside TLS).
    uint64_t bytes_sent = 0, bytes_received = 0;
    /// Modbus: RTU replies with a bad CRC, and malformed, short or unexpected replies (0 for other drivers).
    uint64_t crc_errors = 0, bad_frames = 0;

    /// The stats from the C library's JSON (see ciplink_stats).
    static SessionStats from_json(const std::string& json) {
        SessionStats s;
        Value parsed = parse_json(json);
        auto text = [](const Value& v) { return v.is_null() ? std::nullopt : std::optional<std::string>(v.as_string()); };
        auto secs = [](const Value& v) { return v.is_null() ? std::nullopt : std::optional<double>(v.as_double()); };
        for (auto& kv : parsed.as_struct()) {
            const std::string& k = kv.first;
            const Value& v = kv.second;
            if (k == "state") {
                const std::string& name = v.as_string();
                s.state = name == "connected"      ? ConnectionState::Connected
                          : name == "reconnecting" ? ConnectionState::Reconnecting
                                                   : ConnectionState::Closed;
            } else if (k == "state_seconds") s.state_seconds = v.as_double();
            else if (k == "requests") s.requests = v.as_uint();
            else if (k == "replies") s.replies = v.as_uint();
            else if (k == "errors") s.errors = v.as_uint();
            else if (k == "timeouts") s.timeouts = v.as_uint();
            else if (k == "rejected") s.rejected = v.as_uint();
            else if (k == "reconnects") s.reconnects = v.as_uint();
            else if (k == "last_reconnect_cause") s.last_reconnect_cause = text(v);
            else if (k == "last_error") s.last_error = text(v);
            else if (k == "last_error_time") s.last_error_time = secs(v);
            else if (k == "rtt_last") s.rtt_last = secs(v);
            else if (k == "rtt_avg") s.rtt_avg = secs(v);
            else if (k == "rtt_max") s.rtt_max = secs(v);
            else if (k == "queue_depth") s.queue_depth = v.as_uint();
            else if (k == "oldest_queued") s.oldest_queued = secs(v);
            else if (k == "bytes_sent") s.bytes_sent = v.as_uint();
            else if (k == "bytes_received") s.bytes_received = v.as_uint();
            else if (k == "crc_errors") s.crc_errors = v.as_uint();
            else if (k == "bad_frames") s.bad_frames = v.as_uint();
        }
        return s;
    }
};

/// One batch of a pull subscription (Subscription::next).
struct Changes {
    /// The tags that changed since the previous batch, in subscription order (every tag the first time).
    std::vector<Tag> tags;
    /// Changes dropped since the previous batch: a tag changed again before its change was taken, so only its
    /// latest result is in `tags`.
    uint64_t dropped = 0;
};

/// A running subscription from subscribe or subscribe_pull (movable, not copyable). Destroying it or close()
/// unsubscribes; once that returns its function is not running and will not run again (unless it is done from the
/// subscription's own callback).
class Subscription {
public:
    using Fn = std::function<void(const std::vector<Tag>&)>;

    /// A subscription from subscribe_pull: the next batch of changes, waiting up to `timeout_ms` milliseconds (0
    /// does not wait, a negative value waits forever); nullopt if nothing changed in time. Throws ciplink::Error
    /// (Comm) once the subscription has ended (the driver was closed), and (InvalidArgument) for one with a
    /// function. Holds one pending result per tag, the latest: see Changes::dropped.
    std::optional<Changes> next(int64_t timeout_ms = -1) {
        char* out = nullptr;
        CiplinkStatus st = ciplink_subscription_next(handle_.get(), timeout_ms, &out);
        if (st == CIPLINK_STATUS_TIMEOUT) return std::nullopt;
        detail::check(st);
        Value parsed = parse_json(detail::take(out));
        Changes c;
        for (auto& j : parsed["results"].as_array()) c.tags.push_back(Tag::from(j));
        c.dropped = parsed["dropped"].as_uint();
        return c;
    }

    Subscription(Subscription&&) noexcept = default;
    Subscription& operator=(Subscription&& o) noexcept {
        if (this != &o) {
            close();
            handle_ = std::move(o.handle_);
            fn_ = std::move(o.fn_);
        }
        return *this;
    }
    ~Subscription() { close(); }

    /// Unsubscribes (idempotent).
    void close() noexcept {
        handle_.reset();  // first: after it the callback no longer runs
        fn_.reset();
    }

    /// The raw handle (null once closed).
    CiplinkSubscription* handle() const { return handle_.get(); }

private:
    friend class Driver;
    Subscription(std::unique_ptr<Fn> fn, CiplinkSubscription* raw) : fn_(std::move(fn)), handle_(raw) {}

    struct Free {
        void operator()(CiplinkSubscription* p) const noexcept { ciplink_subscription_free(p); }
    };
    std::unique_ptr<Fn> fn_;
    std::unique_ptr<CiplinkSubscription, Free> handle_;
};

/// A read or write queued by read_request or write_request (movable, not copyable): wait for it with get() or
/// future(), or take it back with cancel() while it is still queued. Destroying it does not cancel it.
class Request {
public:
    Request(Request&&) noexcept = default;
    Request& operator=(Request&&) noexcept = default;

    /// Cancels the request if it is still waiting in the driver's queue: it is never sent, and get() throws
    /// ciplink::Error with CIPLINK_STATUS_CANCELLED. False if it is already in flight (it finishes normally: a
    /// write may be written) or done.
    bool cancel() { return ciplink_request_cancel(handle_.get()); }
    /// Waits for the results; throws ciplink::Error as the future of read_async does.
    std::vector<Tag> get() { return future_.get(); }
    /// The future of the results (get() takes them once).
    std::future<std::vector<Tag>>& future() { return future_; }
    /// The raw handle.
    CiplinkRequest* handle() const { return handle_.get(); }

private:
    friend class Driver;
    Request(std::future<std::vector<Tag>> future, CiplinkRequest* raw) : future_(std::move(future)), handle_(raw) {}

    struct Free {
        void operator()(CiplinkRequest* p) const noexcept { ciplink_request_free(p); }
    };
    std::future<std::vector<Tag>> future_;
    std::unique_ptr<CiplinkRequest, Free> handle_;
};

// ---------------------------------------------------------------------------------------------- drivers

/// Common driver operations; owns the handle (movable, not copyable). Thread-safe.
///
/// A Logix, Slc, Modbus, S7Plus, S7 or OpcUa driver does its I/O on a session thread of its own: calls from several
/// threads queue up, reads queued together go out as one read, and after a lost link the driver reconnects in the
/// background (options "reconnect", "reconnect_min", "reconnect_max", "keep_alive"; see ciplink_logix_new). While it reconnects, reads
/// and writes fail at once with a Comm error. Options "max_queue" (most requests waiting) and "request_deadline"
/// (seconds a request may wait in the queue) bound the queue; both are off by default. stats() reports the
/// connection's counters; option "hex_dump" logs every frame as hex through the Rust log facade.
class Driver {
public:
    Driver(Driver&&) noexcept = default;
    Driver& operator=(Driver&& o) noexcept {
        if (this != &o) {
            handle_ = std::move(o.handle_);  // first: frees the old driver, so the old callback no longer runs
            on_connection_ = std::move(o.on_connection_);
        }
        return *this;
    }
    virtual ~Driver() = default;

    void open() { detail::check(ciplink_open(h())); }
    /// Closes the connection: queued requests fail with "driver closed", subscriptions end, reconnecting stops.
    void close() { detail::check(ciplink_close(h())); }
    bool connected() const { return ciplink_connected(h()); }

    /// Where the link is: closed, connected, or reconnecting in the background. Never blocks.
    ConnectionState connection_state() const {
        switch (ciplink_connection_state(h())) {
            case CIPLINK_CONNECTION_STATE_CONNECTED: return ConnectionState::Connected;
            case CIPLINK_CONNECTION_STATE_RECONNECTING: return ConnectionState::Reconnecting;
            default: return ConnectionState::Closed;
        }
    }

    /// The connection diagnostics (counts, round trips, queue, last error). Never waits for I/O. Throws
    /// (Unsupported) for a plain Cip driver.
    SessionStats stats() const {
        return SessionStats::from_json(json_call([&](char** o) { return ciplink_stats(h(), o); }));
    }
    /// Zeroes the counters of stats() and forgets the last error and reconnect cause.
    void reset_stats() { detail::check(ciplink_reset_stats(h())); }

    /// Calls `f` with each change of the link (connected, disconnected, reconnecting) on the driver's callback
    /// thread; an empty `f` removes it. Once this returns the old function is not running and is destroyed.
    /// Throws (Unsupported) for a plain Cip driver.
    void on_connection(std::function<void(const ConnectionEvent&)> f) {
        if (!f) {
            detail::check(ciplink_set_connection_callback(h(), nullptr, nullptr));
            on_connection_.reset();
            return;
        }
        auto fn = std::make_unique<std::function<void(const ConnectionEvent&)>>(std::move(f));
        auto trampoline = [](void* user, const char* json) {
            try {
                ConnectionEvent e = ConnectionEvent::from_json(json);
                (*static_cast<std::function<void(const ConnectionEvent&)>*>(user))(e);
            } catch (...) {
            }
        };
        detail::check(ciplink_set_connection_callback(h(), trampoline, fn.get()));
        on_connection_ = std::move(fn);  // the old one is no longer called, so destroying it is safe
    }

    /// Sends a generic message; the reply data is the value as Bytes (null if none).
    Tag generic_message(const Message& m) {
        CiplinkMessage c{};
        c.service = m.service;
        c.class_code = m.class_code;
        c.instance = m.instance;
        c.attribute = m.attribute ? int32_t(*m.attribute) : -1;
        c.request_data = m.request_data.data();
        c.request_data_len = m.request_data.size();
        c.connected = m.connected;
        c.unconnected_send = m.unconnected_send;
        c.route_path = m.route_path ? m.route_path->c_str() : nullptr;
        c.name = m.name.c_str();
        char* out = nullptr;
        detail::check(ciplink_generic_message(h(), &c, &out));
        return Tag::from(parse_json(detail::take(out)));
    }

    /// Sends a raw connected CIP message (service, request path, data; no sequence count) over the current CIP
    /// connection and returns the raw reply frame. Does not make the Forward Open (a Logix open() does).
    std::vector<uint8_t> send_connected(const std::vector<uint8_t>& message) {
        return raw_(ciplink_send_connected, message);
    }
    /// Sends a raw unconnected CIP message (SendRRData) and returns the raw reply frame.
    std::vector<uint8_t> send_unconnected(const std::vector<uint8_t>& message) {
        return raw_(ciplink_send_unconnected, message);
    }

    /// The connection size of the next Forward Open.
    uint16_t connection_size() const {
        uint16_t size = 0;
        detail::check(ciplink_connection_size(h(), &size));
        return size;
    }
    /// Sets the connection size (1 to 65535); throws while the CIP connection is open (close first).
    void set_connection_size(uint16_t size) { detail::check(ciplink_set_connection_size(h(), size)); }
    /// The socket timeout in seconds, nullopt if the socket blocks forever.
    std::optional<double> socket_timeout() const {
        double s = 0;
        detail::check(ciplink_socket_timeout(h(), &s));
        if (s < 0) return std::nullopt;
        return s;
    }
    /// Sets the socket timeout (positive seconds, nullopt to block forever); applies to an open connection too.
    void set_socket_timeout(std::optional<double> seconds) {
        detail::check(ciplink_set_socket_timeout(h(), seconds ? *seconds : -1.0));
    }

    /// The identity of the module in backplane `slot` (product_name, serial, ...).
    Value get_module_info(int64_t slot) {
        return parse_json(json_call([&](char** o) { return ciplink_get_module_info(h(), slot, o); }));
    }

    // Device browsing like RSWho. A route is relative to the device at the driver's IP address: "" is that device,
    // "bp/3" the module in slot 3 of its backplane, "bp/2/enet/192.168.1.10" a device behind the module in slot 2.

    /// The identity of the device at `route` (product_name, serial, ...).
    Value get_identity(const std::string& route = "") {
        return parse_json(json_call([&](char** o) { return ciplink_get_identity(h(), route.c_str(), o); }));
    }
    /// What the ciplink device at `route` runs (name, version, detail, summary, ciplink_version, assemblies,
    /// connections), null for any other device. `summary` is the line a device browser shows.
    Value get_app(const std::string& route = "") {
        return parse_json(json_call([&](char** o) { return ciplink_get_app(h(), route.c_str(), o); }));
    }
    /// The ports of the device at `route`: an array of {number, type, type_name, name, address, ip, netmask,
    /// nodes}; `nodes` are the addresses browse_port probes (the slots, or every host of an EtherNet/IP port's
    /// subnet, at most a /24).
    Value get_ports(const std::string& route = "") {
        return parse_json(json_call([&](char** o) { return ciplink_get_ports(h(), route.c_str(), o); }));
    }
    /// Probes every address on `port` of the device at `route` (`nodes`, by default the port's own) from `workers`
    /// connections at once: an array of {route, address, identity (null if nothing answered), error}, in address
    /// order. Each missing device may cost the bridge's ~4 s timeout.
    Value browse_port(const std::string& route, uint16_t port,
                      const std::optional<std::vector<std::string>>& nodes = std::nullopt, size_t workers = 16) {
        std::string list = nodes_json(nodes);
        return parse_json(json_call([&](char** o) {
            return ciplink_browse_port(h(), route.c_str(), port, nodes ? list.c_str() : nullptr, workers, o);
        }));
    }
    /// browse_port, calling `found` on this thread with each node as it answers (in any order) until it returns
    /// false. An exception thrown by `found` stops the scan and is rethrown.
    void scan_port(const std::string& route, uint16_t port, const std::function<bool(const Value&)>& found,
                   const std::optional<std::vector<std::string>>& nodes = std::nullopt, size_t workers = 16) {
        struct Call {
            const std::function<bool(const Value&)>& found;
            std::exception_ptr error;
        } call{found, nullptr};
        auto trampoline = [](void* user, const char* node) -> bool {
            auto c = static_cast<Call*>(user);
            try {
                return c->found(parse_json(node));
            } catch (...) {
                c->error = std::current_exception();
                return false;
            }
        };
        std::string list = nodes_json(nodes);
        detail::check(ciplink_scan_port(h(), route.c_str(), port, nodes ? list.c_str() : nullptr, workers,
                                        trampoline, &call));
        if (call.error) std::rethrow_exception(call.error);
    }

    /// The raw handle for calls this wrapper does not cover.
    CiplinkDriver* handle() const { return h(); }

protected:
    using New = CiplinkStatus (*)(const char*, const char*, CiplinkDriver**);
    Driver(New make, const std::string& path, const std::string& options_json) {
        detail::ensure_abi();
        CiplinkDriver* raw = nullptr;
        detail::check(make(path.c_str(), options_json.empty() ? nullptr : options_json.c_str(), &raw));
        handle_.reset(raw);
    }

    CiplinkDriver* h() const { return handle_.get(); }

    std::vector<Tag> read_(const std::vector<std::string>& tags) {
        std::vector<const char*> ptrs;
        ptrs.reserve(tags.size());
        for (auto& t : tags) ptrs.push_back(t.c_str());
        char* out = nullptr;
        detail::check(ciplink_read(h(), ptrs.data(), ptrs.size(), &out));
        return results(detail::take(out));
    }

    static std::string items_json(const std::vector<std::pair<std::string, Value>>& items) {
        std::string json = "[";
        for (size_t i = 0; i < items.size(); ++i) {
            if (i) json += ',';
            json += '[';
            detail::write_string(items[i].first, json);
            json += ',';
            detail::write_json(items[i].second, json);
            json += ']';
        }
        return json + "]";
    }

    std::vector<Tag> write_(const std::vector<std::pair<std::string, Value>>& items) {
        char* out = nullptr;
        detail::check(ciplink_write(h(), items_json(items).c_str(), &out));
        return results(detail::take(out));
    }

    using Promise = std::promise<std::vector<Tag>>;

    /// The CiplinkDone of read_async_ / write_async_: settles and deletes the promise passed as `user`.
    static void settle_(void* user, CiplinkStatus status, const char* json) {
        std::unique_ptr<Promise> p(static_cast<Promise*>(user));
        try {
            if (status == CIPLINK_STATUS_OK) p->set_value(results(json));
            else p->set_exception(std::make_exception_ptr(Error(status, json)));
        } catch (...) {
            try {
                p->set_exception(std::current_exception());
            } catch (...) {
            }
        }
    }

    /// Queues a request through `submit(done, user)`; the future gets its results or its ciplink::Error.
    template <class F>
    static std::future<std::vector<Tag>> async_(F submit) {
        auto p = std::make_unique<Promise>();
        auto future = p->get_future();
        detail::check(submit(&Driver::settle_, p.get()));  // on failure settle_ is never called
        p.release();  // owned by settle_ now (it may even have run already)
        return future;
    }

    /// `out` (may be null) receives the request handle, for read_request_.
    std::future<std::vector<Tag>> read_async_(const std::vector<std::string>& tags, CiplinkRequest** out = nullptr) {
        std::vector<const char*> ptrs;
        ptrs.reserve(tags.size());
        for (auto& t : tags) ptrs.push_back(t.c_str());
        return async_([&](CiplinkDone done, void* user) {
            return ciplink_read_async(h(), ptrs.data(), ptrs.size(), done, user, out);
        });
    }

    std::future<std::vector<Tag>> write_async_(const std::vector<std::pair<std::string, Value>>& items,
                                               CiplinkRequest** out = nullptr) {
        std::string json = items_json(items);
        return async_([&](CiplinkDone done, void* user) {
            return ciplink_write_async(h(), json.c_str(), done, user, out);
        });
    }

    Request read_request_(const std::vector<std::string>& tags) {
        CiplinkRequest* raw = nullptr;
        auto future = read_async_(tags, &raw);
        return Request(std::move(future), raw);
    }

    Request write_request_(const std::vector<std::pair<std::string, Value>>& items) {
        CiplinkRequest* raw = nullptr;
        auto future = write_async_(items, &raw);
        return Request(std::move(future), raw);
    }

    /// An empty `f` makes a pull subscription (Subscription::next).
    Subscription subscribe_(const std::vector<std::string>& tags, Subscription::Fn f, double interval_s,
                            std::optional<double> deadband) {
        std::vector<const char*> ptrs;
        ptrs.reserve(tags.size());
        for (auto& t : tags) ptrs.push_back(t.c_str());
        std::string options = to_json(Value(Struct{{"interval", Value(interval_s)},
                                                   {"deadband", deadband ? Value(*deadband) : Value()}}));
        std::unique_ptr<Subscription::Fn> fn;
        CiplinkChanges trampoline = nullptr;
        if (f) {
            fn = std::make_unique<Subscription::Fn>(std::move(f));
            trampoline = [](void* user, const char* json) {
                try {
                    (*static_cast<Subscription::Fn*>(user))(results(json));
                } catch (...) {
                }
            };
        }
        CiplinkSubscription* raw = nullptr;
        detail::check(ciplink_subscribe(h(), ptrs.data(), ptrs.size(), options.c_str(), trampoline, fn.get(), &raw));
        return Subscription(std::move(fn), raw);
    }

    using RawSend = CiplinkStatus (*)(const CiplinkDriver*, const uint8_t*, size_t, uint8_t**, size_t*);
    std::vector<uint8_t> raw_(RawSend send, const std::vector<uint8_t>& message) {
        uint8_t* data = nullptr;
        size_t len = 0;
        detail::check(send(h(), message.data(), message.size(), &data, &len));
        std::vector<uint8_t> out(data, data + len);
        ciplink_bytes_free(data, len);
        return out;
    }

    static std::vector<Tag> results(const std::string& json) {
        std::vector<Tag> tags;
        Value parsed = parse_json(json);
        for (auto& j : parsed.as_array()) tags.push_back(Tag::from(j));
        return tags;
    }

    static std::string nodes_json(const std::optional<std::vector<std::string>>& nodes) {
        std::string json = "[";
        if (nodes)
            for (size_t i = 0; i < nodes->size(); ++i) {
                if (i) json += ',';
                detail::write_string((*nodes)[i], json);
            }
        return json + "]";
    }

    /// Runs `f(&out)` and returns the JSON it produced.
    template <class F>
    static std::string json_call(F f) {
        char* out = nullptr;
        detail::check(f(&out));
        return detail::take(out);
    }

private:
    struct Free {
        void operator()(CiplinkDriver* p) const noexcept { ciplink_driver_free(p); }
    };
    // declared before handle_, so it is destroyed after the driver (which stops calling it)
    std::unique_ptr<std::function<void(const ConnectionEvent&)>> on_connection_;
    std::unique_ptr<CiplinkDriver, Free> handle_;
};

// ---------------------------------------------------------------------------------------------- trends

/// One sample of every pen of a trend.
struct TrendSample {
    /// Controller time of the sample, microseconds since 1970 UTC.
    uint64_t timestamp_us = 0;
    /// Time since the trend started, microseconds.
    uint64_t elapsed_us = 0;
    /// One value per pen, in pen order.
    std::vector<Value> values;
};

/// A pen of a trend: the tag and the type sampled ("BOOL" for a bit).
struct TrendPen {
    std::string tag;
    std::string type;
};

/// A running controller-side trend, from Logix::trend (movable, not copyable). Destroying it stops the trend
/// without waiting; close() waits for the cleanup.
class Trend {
public:
    Trend(Trend&&) noexcept = default;
    Trend& operator=(Trend&&) noexcept = default;

    /// The samples uploaded since the last read, oldest first; throws the trend's error once it failed and
    /// every sample was taken.
    std::vector<TrendSample> read() {
        char* out = nullptr;
        detail::check(ciplink_trend_read(h(), &out));
        std::vector<TrendSample> samples;
        Value parsed = parse_json(detail::take(out));
        for (auto& j : parsed.as_array()) {
            samples.push_back({j["timestamp_us"].as_uint(), j["elapsed_us"].as_uint(), j["values"].as_array()});
        }
        return samples;
    }

    /// Stops the trend and waits for its cleanup; throws the trend's error if it failed.
    void close() { detail::check(ciplink_trend_close(h())); }

    std::vector<TrendPen> pens() const {
        std::vector<TrendPen> pens;
        Value state = info();
        for (auto& p : state["pens"].as_array()) pens.push_back({p["tag"].as_string(), p["type"].as_string()});
        return pens;
    }
    uint64_t start_time_us() const { return info()["start_time_us"].as_uint(); }
    /// True until the trend is closed, its duration is over, or it failed.
    bool running() const { return info()["running"].as_bool(); }
    /// Samples uploaded so far, including dropped ones.
    uint64_t received() const { return info()["received"].as_uint(); }
    /// Samples dropped because `capacity` samples were waiting to be read.
    uint64_t dropped() const { return info()["dropped"].as_uint(); }
    /// Why the trend failed, if it did.
    std::optional<std::string> error() const {
        Value e = info()["error"];
        return e.is_null() ? std::nullopt : std::optional<std::string>(e.as_string());
    }

    /// The raw handle for calls this wrapper does not cover.
    CiplinkTrend* handle() const { return h(); }

private:
    friend class Logix;
    explicit Trend(CiplinkTrend* raw) : handle_(raw) {}

    CiplinkTrend* h() const { return handle_.get(); }

    Value info() const {
        char* out = nullptr;
        detail::check(ciplink_trend_info(h(), &out));
        return parse_json(detail::take(out));
    }

    struct Free {
        void operator()(CiplinkTrend* p) const noexcept { ciplink_trend_free(p); }
    };
    std::unique_ptr<CiplinkTrend, Free> handle_;
};

/// A ControlLogix / CompactLogix / Micro800 driver.
class Logix : public Driver {
public:
    /// `path` like "192.168.1.10", "192.168.1.10/2" or a CIP route; `options_json` see ciplink_logix_new.
    explicit Logix(const std::string& path, const std::string& options_json = "")
        : Driver(ciplink_logix_new, path, options_json) {}

    std::vector<Tag> read(const std::vector<std::string>& tags) { return read_(tags); }
    /// One tag (a separate name, as a braced list of strings would be ambiguous with read(vector)).
    Tag read_tag(const std::string& tag) { return read_({tag}).at(0); }
    std::vector<Tag> write(const std::vector<std::pair<std::string, Value>>& items) { return write_(items); }
    Tag write_tag(const std::string& tag, const Value& value) { return write_({{tag, value}}).at(0); }

    /// read() without waiting: the future gets the results, or the ciplink::Error (e.g. Comm while reconnecting or
    /// "driver closed"). Reads queued together, from any thread, go out as one read.
    std::future<std::vector<Tag>> read_async(const std::vector<std::string>& tags) { return read_async_(tags); }
    /// write() without waiting. Writes run in the order queued and are never sent twice.
    std::future<std::vector<Tag>> write_async(const std::vector<std::pair<std::string, Value>>& items) {
        return write_async_(items);
    }
    /// read_async and write_async as a Request, which can also be cancelled while it is queued.
    Request read_request(const std::vector<std::string>& tags) { return read_request_(tags); }
    Request write_request(const std::vector<std::pair<std::string, Value>>& items) { return write_request_(items); }
    /// Reads `tags` every `interval_s` seconds (packed with the other reads) and calls `on_changes` on the driver's
    /// callback thread with the tags whose value or error changed (all of them the first time). With `deadband`,
    /// a numeric change smaller than it is not passed. A failed read is a change to Tag::error (kind "comm").
    Subscription subscribe(const std::vector<std::string>& tags, Subscription::Fn on_changes, double interval_s = 1.0,
                           std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, std::move(on_changes), interval_s, deadband);
    }
    /// subscribe without a function: take the changes with Subscription::next.
    Subscription subscribe_pull(const std::vector<std::string>& tags, double interval_s = 1.0,
                                std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, nullptr, interval_s, deadband);
    }

    /// Starts a controller-side trend: the controller samples `tags` (atomic tags, members or elements of up to
    /// 32 bits, or bits such as "Tag.3") every `period_ms` and the trend uploads them on a connection of its own.
    /// `capacity` samples are kept until read (the oldest are dropped); `duration` seconds stops it by itself.
    Trend trend(const std::vector<std::string>& tags, double period_ms = 10, size_t capacity = 4096,
                std::optional<double> duration = std::nullopt) {
        std::vector<const char*> ptrs;
        ptrs.reserve(tags.size());
        for (auto& t : tags) ptrs.push_back(t.c_str());
        std::string options = "{\"period_ms\":" + std::to_string(period_ms) +
                              ",\"capacity\":" + std::to_string(capacity) +
                              ",\"duration\":" + (duration ? std::to_string(*duration) : "null") + "}";
        CiplinkTrend* raw = nullptr;
        detail::check(ciplink_trend_start(h(), ptrs.data(), ptrs.size(), options.c_str(), &raw));
        return Trend(raw);
    }

    /// Tag definitions, data types, controller info and tag list as JSON text (the Python driver's dicts).
    std::string tags_json() { return json_call([&](char** o) { return ciplink_tags(h(), o); }); }
    std::string data_types_json() { return json_call([&](char** o) { return ciplink_data_types(h(), o); }); }
    std::string info_json() { return json_call([&](char** o) { return ciplink_info(h(), o); }); }
    std::string tag_info_json(const std::string& tag) {
        return json_call([&](char** o) { return ciplink_tag_info(h(), tag.c_str(), o); });
    }
    /// Uploads the tag list: nullopt for controller tags, "*" for all, else a program name. With `cache` it
    /// replaces tags_json(); `tag_namespace_filter` keeps only names (without "Program:X.") starting with it.
    std::string tag_list_json(const std::optional<std::string>& program = std::nullopt, bool cache = true,
                              const std::string& tag_namespace_filter = "") {
        return json_call([&](char** o) {
            return ciplink_tag_list(h(), program ? program->c_str() : nullptr, cache, tag_namespace_filter.c_str(), o);
        });
    }

    /// The PLC clock in microseconds since 1970 UTC; throws ciplink::Error on a failed reply.
    uint64_t get_plc_time() {
        Tag t = Tag::from(parse_json(json_call([&](char** o) { return ciplink_get_plc_time(h(), o); })));
        if (t.error) throw Error(CIPLINK_STATUS_RESPONSE, t.error->message);
        return t.value["microseconds"].as_uint();
    }
    /// Sets the PLC clock (microseconds since 1970 UTC, nullopt for this computer's clock).
    Tag set_plc_time(std::optional<uint64_t> microseconds = std::nullopt) {
        int64_t us = microseconds ? int64_t(*microseconds) : -1;
        return Tag::from(parse_json(json_call([&](char** o) { return ciplink_set_plc_time(h(), us, o); })));
    }

    /// Reads the controller program name.
    std::string get_plc_name() {
        return parse_json(json_call([&](char** o) { return ciplink_get_plc_name(h(), o); })).as_string();
    }
    /// Reads the controller identity plus "keyswitch".
    Value get_plc_info() { return parse_json(json_call([&](char** o) { return ciplink_get_plc_info(h(), o); })); }
    /// Reloads the tag list if the controller's tag table changed; true if it did.
    bool check_tag_table() {
        bool changed = false;
        detail::check(ciplink_check_tag_table(h(), &changed));
        return changed;
    }
    /// The tag table version the tags were loaded at (5 numbers), or null if unknown.
    Value tag_table_version() {
        return parse_json(json_call([&](char** o) { return ciplink_tag_table_version(h(), o); }));
    }
    /// Authenticates this connection for metadata (Description) reads with the bundled credentials.
    Tag authenticate_metadata() {
        return Tag::from(parse_json(json_call(
            [&](char** o) { return ciplink_authenticate_metadata(h(), nullptr, 0, nullptr, 0, o); })));
    }
    /// The same with caller-supplied credentials: the signed certificate and its unencrypted PKCS #1 or
    /// PKCS #8 DER private key. Credentials that do not parse or match throw ciplink::Error (Request).
    Tag authenticate_metadata(const std::vector<uint8_t>& certificate, const std::vector<uint8_t>& private_key_der) {
        // a non-NULL pointer even for an empty vector, so empty input is "bad credentials", not "bundled"
        static const uint8_t none = 0;
        const uint8_t* c = certificate.empty() ? &none : certificate.data();
        const uint8_t* k = private_key_der.empty() ? &none : private_key_der.data();
        return Tag::from(parse_json(json_call([&](char** o) {
            return ciplink_authenticate_metadata(h(), c, certificate.size(), k, private_key_der.size(), o);
        })));
    }
    /// Reads `tags` like read(), but reads a structure (or a range of an array) once instead of several of its
    /// members when that is cheaper at the connection's size. `together` names structures whose requested members
    /// must come from one reply, whatever it costs; if they cannot, those tags get an error.
    std::vector<Tag> read_planned(const std::vector<std::string>& tags,
                                  const std::vector<std::string>& together = {}) {
        std::vector<const char*> names, whole;
        for (auto& t : tags) names.push_back(t.c_str());
        for (auto& t : together) whole.push_back(t.c_str());
        return results(json_call([&](char** o) {
            return ciplink_read_planned(h(), names.data(), names.size(), whole.data(), whole.size(), o);
        }));
    }
    /// Descriptions of `tags` (value is the text); `language` 0x7F is the project default.
    std::vector<Tag> get_tag_descriptions(const std::vector<std::string>& tags, uint16_t language = 0x7F,
                                          const std::string& encoding = "utf-8") {
        std::vector<const char*> ptrs;
        ptrs.reserve(tags.size());
        for (auto& t : tags) ptrs.push_back(t.c_str());
        return results(json_call([&](char** o) {
            return ciplink_get_tag_descriptions(h(), ptrs.data(), ptrs.size(), language, encoding.c_str(), o);
        }));
    }
    Tag get_tag_description(const std::string& tag, uint16_t language = 0x7F,
                            const std::string& encoding = "utf-8") {
        return get_tag_descriptions({tag}, language, encoding).at(0);
    }
};

/// An SLC 500 / MicroLogix driver (data file addresses such as "N7:0" or "N7:0{3}").
class Slc : public Driver {
public:
    explicit Slc(const std::string& path, const std::string& options_json = "")
        : Driver(ciplink_slc_new, path, options_json) {}

    std::vector<Tag> read(const std::vector<std::string>& addresses) { return read_(addresses); }
    Tag read_tag(const std::string& address) { return read_({address}).at(0); }
    std::vector<Tag> write(const std::vector<std::pair<std::string, Value>>& items) { return write_(items); }
    Tag write_tag(const std::string& address, const Value& value) { return write_({{address, value}}).at(0); }

    /// As Logix::read_async, write_async and subscribe.
    std::future<std::vector<Tag>> read_async(const std::vector<std::string>& addresses) {
        return read_async_(addresses);
    }
    std::future<std::vector<Tag>> write_async(const std::vector<std::pair<std::string, Value>>& items) {
        return write_async_(items);
    }
    Request read_request(const std::vector<std::string>& addresses) { return read_request_(addresses); }
    Request write_request(const std::vector<std::pair<std::string, Value>>& items) { return write_request_(items); }
    Subscription subscribe(const std::vector<std::string>& addresses, Subscription::Fn on_changes,
                           double interval_s = 1.0, std::optional<double> deadband = std::nullopt) {
        return subscribe_(addresses, std::move(on_changes), interval_s, deadband);
    }
    Subscription subscribe_pull(const std::vector<std::string>& addresses, double interval_s = 1.0,
                                std::optional<double> deadband = std::nullopt) {
        return subscribe_(addresses, nullptr, interval_s, deadband);
    }

    /// The processor type, e.g. "1747-L552", or null if unknown.
    Value get_processor_type() {
        return parse_json(json_call([&](char** o) { return ciplink_slc_processor_type(h(), o); }));
    }
    /// The data file directory: {"N7": {"elements": n, "length": bytes}, ...}.
    Value get_file_directory() {
        return parse_json(json_call([&](char** o) { return ciplink_slc_file_directory(h(), o); }));
    }
    /// `num_data_logs` records of data log queue `queue_num` (null entries where none was read).
    Value get_datalog_queue(size_t num_data_logs, uint8_t queue_num) {
        return parse_json(
            json_call([&](char** o) { return ciplink_slc_datalog_queue(h(), num_data_logs, queue_num, o); }));
    }
};

/// A plain CIP driver: generic messages only.
class Cip : public Driver {
public:
    explicit Cip(const std::string& path, const std::string& options_json = "")
        : Driver(ciplink_cip_new, path, options_json) {}
};

/// A Modbus TCP, RTU or RTU-over-TCP driver. Tag names come from a map file (option "map_file"); anything else is
/// a plain address such as "hr100:float32" (0-based: holding register 40001 is "hr0"). The CIP calls inherited
/// from Driver (generic_message, get_identity, connection_size, ...) throw ciplink::Error (Unsupported).
class Modbus : public Driver {
public:
    /// `path` like "tcp://10.0.0.9?unit=1", "rtu://COM3?baud=19200&parity=E" or "rtu+tcp://10.0.0.20:4001";
    /// `options_json` see ciplink_modbus_new, e.g. {"map_file": "skid.csv", "word_order": "CDAB"}.
    explicit Modbus(const std::string& path, const std::string& options_json = "")
        : Driver(ciplink_modbus_new, path, options_json) {}

    std::vector<Tag> read(const std::vector<std::string>& tags) { return read_(tags); }
    Tag read_tag(const std::string& tag) { return read_({tag}).at(0); }
    std::vector<Tag> write(const std::vector<std::pair<std::string, Value>>& items) { return write_(items); }
    Tag write_tag(const std::string& tag, const Value& value) { return write_({{tag, value}}).at(0); }

    /// As Logix::read_async, write_async and subscribe; reads queued together are merged into the fewest requests.
    std::future<std::vector<Tag>> read_async(const std::vector<std::string>& tags) { return read_async_(tags); }
    std::future<std::vector<Tag>> write_async(const std::vector<std::pair<std::string, Value>>& items) {
        return write_async_(items);
    }
    Request read_request(const std::vector<std::string>& tags) { return read_request_(tags); }
    Request write_request(const std::vector<std::pair<std::string, Value>>& items) { return write_request_(items); }
    Subscription subscribe(const std::vector<std::string>& tags, Subscription::Fn on_changes, double interval_s = 1.0,
                           std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, std::move(on_changes), interval_s, deadband);
    }
    /// subscribe without a function: take the changes with Subscription::next.
    Subscription subscribe_pull(const std::vector<std::string>& tags, double interval_s = 1.0,
                                std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, nullptr, interval_s, deadband);
    }

    /// Read Device Identification (FC43 / MEI 14) of `unit` (nullopt: the path's unit): {"vendor_name",
    /// "product_code", "revision", "vendor_url", "product_name", "model_name", "user_application_name"}.
    Value device_info(std::optional<uint8_t> unit = std::nullopt) {
        int32_t u = unit ? int32_t(*unit) : -1;
        return parse_json(json_call([&](char** o) { return ciplink_modbus_device_info(h(), u, o); }));
    }
    /// The map file's rows in file order: {"name", "area", "address", "bit", "type", "cip_type", "count", "order",
    /// "unit", "scale", "offset", "units", "description", "writable"}. No I/O.
    Value tags() { return parse_json(json_call([&](char** o) { return ciplink_modbus_tags(h(), o); })); }
    /// Sends one raw PDU (function code and data) and returns the reply PDU; an exception reply throws
    /// ciplink::Error (Response).
    std::vector<uint8_t> send_pdu(const std::vector<uint8_t>& pdu, std::optional<uint8_t> unit = std::nullopt) {
        int32_t u = unit ? int32_t(*unit) : -1;
        uint8_t* data = nullptr;
        size_t len = 0;
        detail::check(ciplink_modbus_send_pdu(h(), u, pdu.data(), pdu.size(), &data, &len));
        std::vector<uint8_t> out(data, data + len);
        ciplink_bytes_free(data, len);
        return out;
    }
};

/// A Siemens S7-1500 / S7-1200 driver over S7comm-plus with TLS (secure PG/HMI communication, S7-1500 firmware 2.9 and
/// later, S7-1200 4.5 and later). Tag names are TIA style ("Line1.Conveyor.Speed", "Line1.Items[3]", PLC tags by their
/// bare name). The CIP calls inherited from Driver (generic_message, get_identity, connection_size, ...) throw
/// ciplink::Error (Unsupported).
class S7Plus : public Driver {
public:
    /// `path` like "192.168.0.10" or "192.168.0.10:102"; `options_json` see ciplink_s7plus_new, e.g.
    /// {"tls_fingerprint": "AB:CD:...", "init_tags": false}.
    explicit S7Plus(const std::string& path, const std::string& options_json = "")
        : Driver(ciplink_s7plus_new, path, options_json) {}

    std::vector<Tag> read(const std::vector<std::string>& tags) { return read_(tags); }
    Tag read_tag(const std::string& tag) { return read_({tag}).at(0); }
    std::vector<Tag> write(const std::vector<std::pair<std::string, Value>>& items) { return write_(items); }
    Tag write_tag(const std::string& tag, const Value& value) { return write_({{tag, value}}).at(0); }

    /// As Logix::read_async, write_async and subscribe; reads queued together are merged, at most the PLC's limit
    /// (usually 100) items per request.
    std::future<std::vector<Tag>> read_async(const std::vector<std::string>& tags) { return read_async_(tags); }
    std::future<std::vector<Tag>> write_async(const std::vector<std::pair<std::string, Value>>& items) {
        return write_async_(items);
    }
    Request read_request(const std::vector<std::string>& tags) { return read_request_(tags); }
    Request write_request(const std::vector<std::pair<std::string, Value>>& items) { return write_request_(items); }
    Subscription subscribe(const std::vector<std::string>& tags, Subscription::Fn on_changes, double interval_s = 1.0,
                           std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, std::move(on_changes), interval_s, deadband);
    }
    /// subscribe without a function: take the changes with Subscription::next.
    Subscription subscribe_pull(const std::vector<std::string>& tags, double interval_s = 1.0,
                                std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, nullptr, interval_s, deadband);
    }

    /// Top-level tags (data blocks and I/Q/M PLC tags) by name: {name, type, kind, softdatatype, dims,
    /// lower_bounds, string_length, lid, member_crc, hmi_visible, hmi_accessible, hmi_read_only, description
    /// (a data block's comment, else null)}. No I/O.
    Value tags() { return parse_json(json_call([&](char** o) { return ciplink_tags(h(), o); })); }
    /// Structure types by name: {name, rid, interface_timestamp, members}. No I/O.
    Value data_types() { return parse_json(json_call([&](char** o) { return ciplink_data_types(h(), o); })); }
    /// Every symbol, flat: an array of {name, type, dims, access, crc, hmi_visible, hmi_accessible,
    /// hmi_read_only}. Browses first if needed.
    Value tag_list() {
        return parse_json(json_call([&](char** o) { return ciplink_tag_list(h(), nullptr, false, nullptr, o); }));
    }
    /// One name resolved, as a tag_list() entry; an unknown name throws (Request).
    Value tag_info(const std::string& name) {
        return parse_json(json_call([&](char** o) { return ciplink_tag_info(h(), name.c_str(), o); }));
    }
    /// CPU information: {name, order_number, serial_number, hardware_version, firmware, engineering_version,
    /// project, protection_level, max_read, max_write}.
    Value plc_info() { return parse_json(json_call([&](char** o) { return ciplink_get_plc_info(h(), o); })); }
    /// "AB:CD:..." (SHA-256) of the certificate presented at the latest TLS handshake, nullopt before one. Pin it
    /// with the "tls_fingerprint" option.
    std::optional<std::string> fingerprint() {
        Value v = parse_json(json_call([&](char** o) { return ciplink_s7plus_fingerprint(h(), o); }));
        return v.is_null() ? std::nullopt : std::optional<std::string>(v.as_string());
    }
    /// Browses the symbol table again; true if the tags or types changed.
    bool refresh_tags() {
        bool changed = false;
        detail::check(ciplink_s7plus_refresh_tags(h(), &changed));
        return changed;
    }
    /// The number of browses whose result differed (0 before the first browse); it changes when the tags or
    /// types change. No I/O.
    uint64_t tags_version() {
        uint64_t version = 0;
        detail::check(ciplink_s7plus_tags_version(h(), &version));
        return version;
    }
};

/// A classic S7comm driver (ISO-on-TCP) for Siemens S7-300 / S7-400 CPUs, and S7-1200 / S7-1500 CPUs with PUT/GET
/// enabled. Tag names are absolute addresses: "DB1.DBX0.0", "DB1.DBW2:INT", "DB1.DBD4:REAL{10}", "MW10", "I0.1",
/// "Q1.0", "DB2.DBB0:STRING[20]", "T5", "C3". The CIP and symbol calls inherited from Driver (generic_message,
/// get_identity, connection_size, ...) throw ciplink::Error (Unsupported).
class S7 : public Driver {
public:
    /// `path` like "192.0.2.10" or "192.0.2.10:102"; `options_json` see ciplink_s7_new, e.g.
    /// {"rack": 0, "slot": 2}.
    explicit S7(const std::string& path, const std::string& options_json = "")
        : Driver(ciplink_s7_new, path, options_json) {}

    std::vector<Tag> read(const std::vector<std::string>& tags) { return read_(tags); }
    Tag read_tag(const std::string& tag) { return read_({tag}).at(0); }
    std::vector<Tag> write(const std::vector<std::pair<std::string, Value>>& items) { return write_(items); }
    Tag write_tag(const std::string& tag, const Value& value) { return write_({{tag, value}}).at(0); }

    /// As Logix::read_async, write_async and subscribe; reads queued together go out as the fewest requests the
    /// negotiated PDU size allows.
    std::future<std::vector<Tag>> read_async(const std::vector<std::string>& tags) { return read_async_(tags); }
    std::future<std::vector<Tag>> write_async(const std::vector<std::pair<std::string, Value>>& items) {
        return write_async_(items);
    }
    Request read_request(const std::vector<std::string>& tags) { return read_request_(tags); }
    Request write_request(const std::vector<std::pair<std::string, Value>>& items) { return write_request_(items); }
    Subscription subscribe(const std::vector<std::string>& tags, Subscription::Fn on_changes, double interval_s = 1.0,
                           std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, std::move(on_changes), interval_s, deadband);
    }
    /// subscribe without a function: take the changes with Subscription::next.
    Subscription subscribe_pull(const std::vector<std::string>& tags, double interval_s = 1.0,
                                std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, nullptr, interval_s, deadband);
    }

    /// The CPU identity (Read SZL): {order_number, firmware, module_type, module_name, station_name,
    /// serial_number (each a string or null), pdu_size}.
    Value plc_info() { return parse_json(json_call([&](char** o) { return ciplink_get_plc_info(h(), o); })); }
    /// The PDU size setup communication negotiated, 0 before the first open. No I/O.
    uint16_t pdu_size() {
        uint16_t size = 0;
        detail::check(ciplink_s7_pdu_size(h(), &size));
        return size;
    }
};

/// An OPC UA client (any OPC UA server: PLCs, gateways, SCADA). Tags are NodeId strings ("ns=2;s=Line1.Speed",
/// "i=2258", "nsu=urn:example;s=Line1.Speed"); a result's type is the OPC UA built-in type name ("Double",
/// "Int32[3]"). Subscriptions are OPC UA monitored items: the server reports changes. The CIP calls inherited from
/// Driver and the socket timeout throw ciplink::Error (Unsupported).
class OpcUa : public Driver {
public:
    /// `url` like "opc.tcp://192.0.2.10:4840"; `options_json` see ciplink_opcua_new, e.g.
    /// {"security_policy": "Basic256Sha256", "security_mode": "SignAndEncrypt", "username": "operator",
    /// "password": "..."}.
    explicit OpcUa(const std::string& url, const std::string& options_json = "")
        : Driver(ciplink_opcua_new, url, options_json) {}

    std::vector<Tag> read(const std::vector<std::string>& tags) { return read_(tags); }
    Tag read_tag(const std::string& tag) { return read_({tag}).at(0); }
    std::vector<Tag> write(const std::vector<std::pair<std::string, Value>>& items) { return write_(items); }
    Tag write_tag(const std::string& tag, const Value& value) { return write_({{tag, value}}).at(0); }

    /// As Logix::read_async, write_async and subscribe; reads queued together go out as one Read request.
    std::future<std::vector<Tag>> read_async(const std::vector<std::string>& tags) { return read_async_(tags); }
    std::future<std::vector<Tag>> write_async(const std::vector<std::pair<std::string, Value>>& items) {
        return write_async_(items);
    }
    Request read_request(const std::vector<std::string>& tags) { return read_request_(tags); }
    Request write_request(const std::vector<std::pair<std::string, Value>>& items) { return write_request_(items); }
    /// An OPC UA subscription with publishing interval `interval_s` and a monitored item per node.
    Subscription subscribe(const std::vector<std::string>& tags, Subscription::Fn on_changes, double interval_s = 1.0,
                           std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, std::move(on_changes), interval_s, deadband);
    }
    /// subscribe without a function: take the changes with Subscription::next.
    Subscription subscribe_pull(const std::vector<std::string>& tags, double interval_s = 1.0,
                                std::optional<double> deadband = std::nullopt) {
        return subscribe_(tags, nullptr, interval_s, deadband);
    }

    /// The children of `node` ("i=85", the Objects folder, to start): an array of {node_id, browse_name,
    /// display_name, node_class, data_type (a variable's type name, else null)}.
    Value browse(const std::string& node = "i=85") {
        return parse_json(json_call([&](char** o) { return ciplink_opcua_browse(h(), node.c_str(), o); }));
    }
};

/// The ListIdentity reply of the device at `path`, or null if it refused.
inline Value list_identity(const std::string& path) {
    detail::ensure_abi();
    char* o = nullptr;
    detail::check(ciplink_list_identity(path.c_str(), &o));
    return parse_json(detail::take(o));
}

/// Devices answering a ListIdentity broadcast (takes a few seconds).
inline Value discover(const std::string& broadcast = "255.255.255.255") {
    detail::ensure_abi();
    char* o = nullptr;
    detail::check(ciplink_discover(broadcast.c_str(), &o));
    return parse_json(detail::take(o));
}

// ---------------------------------------------------------------------------------------------- tag server

/// A tag server (see `ciplink-server`) running in this process on threads of its own (movable, not copyable).
/// Destroying it stops it; stop() does the same and throws if the shutdown failed.
class Server {
public:
    /// Starts the server of a config file (the TOML file of `ciplink-server run --config`) and returns once it
    /// listens. `mock` serves simulated values from each PLC's mock_tags file; `host` and `port` override the
    /// config's (port 0 picks a free port).
    explicit Server(const std::string& config_path, bool mock = false, std::optional<std::string> host = std::nullopt,
                    std::optional<uint16_t> port = std::nullopt) {
        Struct options{{"mock", Value(mock)}};
        if (host) options.emplace_back("host", Value(*host));
        if (port) options.emplace_back("port", Value(int64_t(*port)));
        detail::ensure_abi();
        CiplinkServer* raw = nullptr;
        detail::check(ciplink_server_start(config_path.c_str(), to_json(Value(options)).c_str(), &raw));
        handle_.reset(raw);
    }
    Server(Server&&) noexcept = default;
    Server& operator=(Server&&) noexcept = default;

    /// The address it listens on, e.g. "127.0.0.1:8765".
    std::string address() const {
        char* out = nullptr;
        detail::check(ciplink_server_address(handle_.get(), &out));
        return detail::take(out);
    }

    /// Stops the server: pressed buttons are released, the PLC connections closed, the audit log flushed.
    void stop() { detail::check(ciplink_server_stop(handle_.release())); }

private:
    struct Stop {
        void operator()(CiplinkServer* p) const noexcept { ciplink_server_stop(p); }
    };
    std::unique_ptr<CiplinkServer, Stop> handle_;
};

// ---------------------------------------------------------------------------------------------- adapter

/// The setup of an Adapter: ciplink as an EtherNet/IP I/O device that a Logix controller owns. Assemblies are
/// (instance, size in bytes). The keys are those of ciplink_adapter_start.
struct AdapterConfig {
    std::vector<std::pair<uint32_t, size_t>> inputs, outputs, configs;
    /// Identity object. vendor_id 0 is a placeholder: a device shipped with an EDS needs its vendor's own ID.
    uint16_t vendor_id = 0, device_type = 0x2B, product_code = 1;
    std::pair<uint8_t, uint8_t> revision{1, 1};
    uint32_t serial = 0;
    std::string product_name = "ciplink adapter";
    /// Shown by device browsers next to the ciplink badge.
    std::string app_name, app_version;
    /// The EDS served by the File object (empty for none).
    std::vector<uint8_t> eds;
    std::string eds_name = "ciplink.eds";
    /// The local IPv4 address (the network card); ports 0 pick free ones.
    std::string bind = "0.0.0.0";
    uint16_t port = 44818, io_port = 2222;
    /// Accepted RPIs, in seconds.
    double rpi_min = 0.002, rpi_max = 3.2;
    uint32_t input_only_heartbeat = 238, listen_only_heartbeat = 237;
    /// Most TCP sessions served at once; a TCP session silent for idle_timeout seconds is closed (0: never).
    uint32_t max_sessions = 64;
    double idle_timeout = 120;

    std::string to_json() const {
        auto sizes = [](const std::vector<std::pair<uint32_t, size_t>>& list) {
            Struct out;
            for (auto& [instance, size] : list) out.emplace_back(std::to_string(instance), Value(int64_t(size)));
            return Value(out);
        };
        Struct identity{{"vendor_id", Value(int64_t(vendor_id))},
                        {"device_type", Value(int64_t(device_type))},
                        {"product_code", Value(int64_t(product_code))},
                        {"revision", Value(Array{Value(int64_t(revision.first)), Value(int64_t(revision.second))})},
                        {"serial", Value(int64_t(serial))},
                        {"product_name", Value(product_name)}};
        Struct config{
            {"inputs", sizes(inputs)},
            {"outputs", sizes(outputs)},
            {"configs", sizes(configs)},
            {"identity", Value(identity)},
            {"app_name", Value(app_name)},
            {"app_version", Value(app_version)},
            {"eds_name", Value(eds_name)},
            {"bind", Value(bind)},
            {"port", Value(int64_t(port))},
            {"io_port", Value(int64_t(io_port))},
            {"rpi_min", Value(rpi_min)},
            {"rpi_max", Value(rpi_max)},
            {"input_only_heartbeat", Value(int64_t(input_only_heartbeat))},
            {"listen_only_heartbeat", Value(int64_t(listen_only_heartbeat))},
            {"max_sessions", Value(int64_t(max_sessions))},
            {"idle_timeout", Value(idle_timeout)},
        };
        if (!eds.empty()) config.emplace_back("eds", Value(Bytes{eds}));
        return ciplink::to_json(Value(config));
    }
};

/// An output assembly's latest data and the controller's run bit.
struct AdapterOutput {
    std::vector<uint8_t> data;
    bool run = false;
};

/// A running adapter (movable, not copyable); destroying it stops it. The I/O runs on the library's threads, so
/// a slow application never makes a packet late. Thread-safe: one thread can wait in next_event() while others
/// set inputs.
class Adapter {
public:
    explicit Adapter(const AdapterConfig& config) {
        detail::ensure_abi();
        CiplinkAdapter* raw = nullptr;
        detail::check(ciplink_adapter_start(config.to_json().c_str(), &raw));
        handle_.reset(raw);
    }
    Adapter(Adapter&&) noexcept = default;
    Adapter& operator=(Adapter&&) noexcept = default;

    /// "ip:port" of explicit messages and ListIdentity.
    std::string address() const { return addresses()["address"].as_string(); }
    /// "ip:port" of class 1 I/O.
    std::string io_address() const { return addresses()["io_address"].as_string(); }

    /// Sets an input assembly's data, sent in the next T->O packets; shorter data leaves the rest zero.
    void set_input(uint32_t instance, const std::vector<uint8_t>& data) {
        detail::check(ciplink_adapter_set_input(h(), instance, data.data(), data.size()));
    }
    std::vector<uint8_t> input(uint32_t instance) {
        return bytes_([&](uint8_t** o, size_t* n) { return ciplink_adapter_input(h(), instance, o, n); });
    }
    /// The latest data and run bit of an output assembly (run is false before the first packet and after the owner
    /// closed or timed out).
    AdapterOutput output(uint32_t instance) {
        AdapterOutput out;
        out.data = bytes_([&](uint8_t** o, size_t* n) { return ciplink_adapter_output(h(), instance, o, n, &out.run); });
        return out;
    }
    /// A configuration assembly's data, as the last Forward Open with data sent it.
    std::vector<uint8_t> config(uint32_t instance) {
        return bytes_([&](uint8_t** o, size_t* n) { return ciplink_adapter_config(h(), instance, o, n); });
    }

    /// The next event, waiting up to `timeout_seconds` (nullopt: until one comes or the adapter stops); null if
    /// none came. An event has "event": "opened", "closed" or "timed_out" with "connection", "output" with
    /// "instance", or "config" with "instance" and "data".
    Value next_event(std::optional<double> timeout_seconds = std::nullopt) {
        double timeout = timeout_seconds ? *timeout_seconds : -1.0;
        return json_([&](char** o) { return ciplink_adapter_next_event(h(), timeout, o); });
    }
    /// The open class 1 connections: kind, originator, o_t_rpi and t_o_rpi (seconds), input, input_size, output
    /// (null unless an owner), output_size, multicast, o_t_id and t_o_id.
    Value connections() { return json_([&](char** o) { return ciplink_adapter_connections(h(), o); }); }
    /// Sets the status text device browsers show, e.g. "station 2".
    void set_detail(const std::string& text) { detail::check(ciplink_adapter_set_detail(h(), text.c_str())); }
    /// produced packets, late ones (1 ms or more) and max_late (seconds).
    Value stats() { return json_([&](char** o) { return ciplink_adapter_stats(h(), o); }); }
    /// Stops the adapter: a thread waiting in next_event() returns null; later calls throw.
    void stop() { detail::check(ciplink_adapter_stop(h())); }

    /// The raw handle for calls this wrapper does not cover.
    CiplinkAdapter* handle() const { return h(); }

private:
    CiplinkAdapter* h() const { return handle_.get(); }

    Value addresses() const { return json_([&](char** o) { return ciplink_adapter_addresses(h(), o); }); }

    template <class F>
    static Value json_(F f) {
        char* out = nullptr;
        detail::check(f(&out));
        return parse_json(detail::take(out));
    }

    template <class F>
    static std::vector<uint8_t> bytes_(F f) {
        uint8_t* data = nullptr;
        size_t len = 0;
        detail::check(f(&data, &len));
        std::vector<uint8_t> out(data, data + len);
        ciplink_bytes_free(data, len);
        return out;
    }

    struct Free {
        void operator()(CiplinkAdapter* p) const noexcept { ciplink_adapter_free(p); }
    };
    std::unique_ptr<CiplinkAdapter, Free> handle_;
};

inline std::string version() { return ciplink_version(); }

/// The ABI version of the loaded library (CIPLINK_ABI_VERSION of the header it was built with). Every constructor
/// checks it against this header's once and throws ciplink::Error (Unsupported) on a mismatch.
inline uint32_t abi_version() { return ciplink_abi_version(); }

/// A log record: its level, its target (the Rust module, e.g. "ciplink::session", or "ciplink::traffic" for the
/// hex dump of the "hex_dump" option) and its message.
using LogFn = std::function<void(CiplinkLogLevel level, const std::string& target, const std::string& message)>;

/// Passes the library's log records at `level` or more severe to `f`, for the whole process (every driver); an
/// empty `f` turns logging off. `f` runs on the library thread that logs, possibly on several threads at once and
/// sometimes while the library holds a driver's lock, so it must be thread-safe; an exception it throws is dropped.
/// It must not call into the library (neither set_log_callback nor a driver: that can deadlock); copy the record
/// and hand it to another thread for anything more. Once this
/// returns the old function is not running and is destroyed. Throws ciplink::Error (Unsupported) if another Rust
/// logger runs in this process.
inline void set_log_callback(LogFn f, CiplinkLogLevel level = CIPLINK_LOG_LEVEL_INFO) {
    detail::ensure_abi();
    static std::mutex lock;
    static LogFn* current = nullptr;  // never destroyed at exit: a library thread may still log then
    std::lock_guard<std::mutex> guard(lock);
    if (!f) {
        detail::check(ciplink_set_log_callback(nullptr, nullptr, 0));
        delete current;
        current = nullptr;
        return;
    }
    auto fn = std::make_unique<LogFn>(std::move(f));
    auto trampoline = [](void* user, CiplinkLogLevel lvl, const char* target, const char* message) {
        try {
            (*static_cast<LogFn*>(user))(lvl, target, message);
        } catch (...) {
        }
    };
    detail::check(ciplink_set_log_callback(trampoline, fn.get(), int32_t(level)));
    delete current;  // no longer called
    current = fn.release();
}

}  // namespace ciplink

#endif  // CIPLINK_HPP
