// Tests of the C++ wrapper against the ciplink-sim binary over TCP:
//   test_ciplink <logix port> <slc port> [credentials fixture] [modbus tcp port] [modbus rtu port] [modbus map]
// with the simulator serving tools/sim/example_controller.json and tools/sim/example_slc.json; the fixture is
// crates/ciplink/tests/fixtures/logix_descriptions.json (synthetic metadata credentials). The Modbus tests run
// when the last three are given: tools/sim/example_modbus.json served with --framing mbap and --framing rtu, and
// tools/sim/example_modbus_map.csv.
#include "ciplink.hpp"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <future>
#include <mutex>
#include <cstdlib>
#include <filesystem>
#include <cmath>
#include <fstream>
#include <iterator>
#include <functional>
#include <iostream>
#include <string>
#include <thread>

namespace {

int failures = 0;
int checks = 0;

#define CHECK(cond)                                                                    \
    do {                                                                               \
        ++checks;                                                                      \
        if (!(cond)) {                                                                 \
            ++failures;                                                                \
            std::cerr << __FILE__ << ":" << __LINE__ << ": CHECK failed: " #cond "\n"; \
        }                                                                              \
    } while (0)

template <class F>
void expect_error(CiplinkStatus status, F f) {
    ++checks;
    try {
        f();
        ++failures;
        std::cerr << "expected ciplink::Error " << int(status) << ", nothing thrown\n";
    } catch (const ciplink::Error& e) {
        if (e.status() != status) {
            ++failures;
            std::cerr << "expected status " << int(status) << ", got " << int(e.status()) << ": " << e.what() << "\n";
        } else if (std::string(e.what()).empty()) {
            ++failures;
            std::cerr << "error without a message\n";
        }
    }
}

void run(const char* name, const std::function<void()>& f) {
    int before = failures;
    try {
        f();
    } catch (const std::exception& e) {
        ++failures;
        std::cerr << name << ": unexpected exception: " << e.what() << "\n";
    }
    std::cout << (failures == before ? "ok   " : "FAIL ") << name << "\n";
}

std::string logix_path, slc_path;
std::string modbus_tcp_port, modbus_rtu_port, modbus_map;

/// Options naming the example map file.
std::string modbus_options() {
    return "{\"map_file\":" + ciplink::to_json(ciplink::Value(modbus_map)) + ",\"socket_timeout\":0.5}";
}

std::string fixture_path;

/// A hex field of the synthetic credentials in the reference fixture (logix_descriptions.json).
std::vector<uint8_t> fixture_bytes(const std::string& field) {
    std::ifstream in(fixture_path, std::ios::binary);
    std::string text((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
    size_t at = text.find("\"credentials\"");
    if (at == std::string::npos) return {};
    at = text.find("\"" + field + "\": \"", at);
    if (at == std::string::npos) return {};
    at += field.size() + 5;
    std::vector<uint8_t> out;
    while (at + 1 < text.size() && text[at] != '"') {
        out.push_back(uint8_t(std::stoul(text.substr(at, 2), nullptr, 16)));
        at += 2;
    }
    return out;
}

using ciplink::Array;
using ciplink::Bytes;
using ciplink::Struct;
using ciplink::Value;

}  // namespace

#include "s7plus_tests.inc"
#include "s7_tests.inc"
#include "opcua_tests.inc"

int main(int argc, char** argv) {
    if (argc < 3) {
        std::cerr << "usage: test_ciplink <logix port> <slc port>\n";
        return 2;
    }
    logix_path = std::string("127.0.0.1:") + argv[1];
    slc_path = std::string("127.0.0.1:") + argv[2];
    if (argc > 3) fixture_path = argv[3];
    if (argc > 6) {
        modbus_tcp_port = argv[4];
        modbus_rtu_port = argv[5];
        modbus_map = argv[6];
    }

    run("abi_version_matches_and_a_mismatch_says_so", [] {
        CHECK(ciplink::abi_version() == CIPLINK_ABI_VERSION);
        ciplink::detail::ensure_abi();
        try {
            ciplink::detail::check_abi(CIPLINK_ABI_VERSION + 1);
            CHECK(false);
        } catch (const ciplink::Error& e) {
            CHECK(e.status() == CIPLINK_STATUS_UNSUPPORTED);
            CHECK(std::string(e.what()) == "ciplink.dll ABI " + std::to_string(CIPLINK_ABI_VERSION + 1) +
                                               ", wrapper expects " + std::to_string(CIPLINK_ABI_VERSION));
        }
    });

    run("json_roundtrip", [] {
        Value v = Struct{{"a", int64_t(-5)},
                         {"b", Array{Value(true), Value(1.5), Value("x\"\n")}},
                         {"c", Bytes{{0x00, 0xab}}},
                         {"d", uint64_t(18446744073709551615ULL)},
                         {"e", std::nan("")}};
        std::string j = ciplink::to_json(v);
        Value back = ciplink::parse_json(j);
        CHECK(ciplink::to_json(back) == j);
        CHECK(back["a"].as_int() == -5);
        CHECK(back["b"][2].as_string() == "x\"\n");
        CHECK(back["c"].get<Bytes>().data.size() == 2);
        CHECK(back["d"].as_uint() == 18446744073709551615ULL);
        CHECK(std::isnan(back["e"].as_double()));
        CHECK(ciplink::parse_json("\"\\u00e9\\ud83d\\ude00\"").as_string() == "\xc3\xa9\xf0\x9f\x98\x80");
        CHECK(ciplink::parse_json("2.0").is<double>());
        CHECK(ciplink::parse_json("2").is<int64_t>());
        // a char is a one-character string; the 8-bit integer types stay integers
        CHECK(ciplink::to_json(Value('q')) == "\"q\"");
        CHECK(ciplink::to_json(Value(int8_t(-3))) == "-3" && ciplink::to_json(Value(uint8_t(200))) == "200");
    });

    run("read_atomic", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        CHECK(plc.connected());
        auto r = plc.read({"dint1", "sint1", "lint1", "ulint1", "real1", "lreal1"});
        CHECK(r.size() == 6);
        CHECK(r[0] && r[0].value.as_int() == 2147483647 && r[0].type == std::string("DINT"));
        CHECK(r[1].value.as_int() == 100);
        CHECK(r[2].value.as_int() == INT64_MIN);
        CHECK(r[3].value.as_uint() == 18446744073709551615ULL);
        CHECK(r[4].value.as_double() == 3.25);
        CHECK(r[5].value.as_double() == 1e100);
    });

    run("write_atomic", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        CHECK(plc.write_tag("dint1", 1234));
        CHECK(plc.write_tag("real1", 0.5));
        CHECK(plc.write_tag("lint1", int64_t(-9000000000LL)));
        CHECK(plc.read_tag("dint1").value.as_int() == 1234);
        CHECK(plc.read_tag("real1").value.as_double() == 0.5);
        CHECK(plc.read_tag("lint1").value.as_int() == -9000000000LL);
    });

    run("array", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        auto t = plc.read_tag("dint_ary[1]{3}");
        CHECK(t.value == Value(Array{100, 200, 300}));
        CHECK(plc.write_tag("dint_ary[0]{2}", Array{7, 8}));
        CHECK(plc.read_tag("dint_ary[0]{2}").value == Value(Array{7, 8}));
        CHECK(plc.read_tag("real_ary{5}").value.as_array().size() == 5);
    });

    run("struct", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        auto t = plc.read_tag("udt1");
        CHECK(t && t.value["dint"].as_int() == 10);
        CHECK(t.type == std::string("AtomicUDT"));
        Struct s{{"bool", false}, {"sint", 1}, {"int", 2}, {"dint", 3}, {"lint", 4}, {"real", 0.25}};
        CHECK(plc.write_tag("udt1", s));
        CHECK(plc.read_tag("udt1.real").value.as_double() == 0.25);
        CHECK(plc.read_tag("timer1.PRE").value.as_int() == 5000);
    });

    run("string", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        CHECK(plc.read_tag("str1").value.as_string() == "Hello Logix");
        CHECK(plc.write_tag("str20", "hi there"));
        CHECK(plc.read_tag("str20").value.as_string() == "hi there");
        auto too_long = plc.write_tag("str20", std::string(30, 'x'));
        CHECK(!too_long && too_long.error);
    });

    run("bit", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        CHECK(plc.read_tag("bool1").value.as_bool() == true);
        CHECK(plc.write_tag("bool2", true));
        CHECK(plc.read_tag("bool2").value.as_bool() == true);
        CHECK(plc.write_tag("dint_ary[5].3", true));
        CHECK(plc.read_tag("dint_ary[5].3").value.as_bool() == true);
        CHECK(plc.read_tag("bool_ary[0]").value.as_bool() == true);
    });

    run("tag_errors_are_data", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        auto r = plc.read({"no_such_tag", "int1"});
        CHECK(!r[0] && r[0].error && r[0].error->kind == "not_found");
        CHECK(r[0].value.is_null());
        CHECK(r[1] && r[1].value.as_int() == -1234);
        auto w = plc.write_tag("sint1", 1000);
        CHECK(!w && w.error->kind == "bad_value");
    });

    run("call_errors_throw", [] {
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [] { ciplink::Logix plc("127.0.0.1", "{bad json"); });
        expect_error(CIPLINK_STATUS_COMM, [] {
            ciplink::Logix plc("127.0.0.1:1", R"({"socket_timeout": 1})");
            plc.open();
        });
        ciplink::Cip cip(logix_path);
        expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] {
            char* out = nullptr;
            ciplink::detail::check(ciplink_tags(cip.handle(), &out));
        });
    });

    run("tags_info_and_time", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        Value tags = ciplink::parse_json(plc.tags_json());
        CHECK(tags["dint1"]["data_type"].as_string() == "DINT");
        CHECK(ciplink::parse_json(plc.info_json())["product_name"].as_string() == "1756-SIM/A");
        CHECK(ciplink::parse_json(plc.tag_info_json("udt1.dint"))["data_type"].as_string() == "DINT");
        CHECK(ciplink::parse_json(plc.data_types_json()).as_struct().size() > 0);
        CHECK(ciplink::parse_json(plc.tag_list_json()).as_array().size() > 0);
        CHECK(plc.set_plc_time(uint64_t(1700000000000000ULL)));
        CHECK(plc.get_plc_time() >= 1700000000000000ULL);
    });

    run("generic_message", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        ciplink::Message m;
        m.service = 0x0e;  // Get Attribute Single
        m.class_code = 1;  // Identity
        m.instance = 1;
        m.attribute = 3;  // product code
        m.connected = false;
        m.name = "product_code";
        auto t = plc.generic_message(m);
        CHECK(t && t.tag == "product_code");
        CHECK(t.value.get<Bytes>().data == std::vector<uint8_t>({0xa6, 0x00}));
        CHECK(ciplink::list_identity(logix_path)["product_name"].as_string() == "1756-SIM/A");
    });

    run("slc", [] {
        ciplink::Slc slc(slc_path);
        slc.open();
        CHECK(slc.write_tag("N7:1", 42));
        CHECK(slc.read_tag("N7:1").value.as_int() == 42);
        CHECK(slc.read_tag("N7:0{2}").value.as_array().size() == 2);
        CHECK(!slc.read_tag("N99:0"));
    });

    run("threads_share_a_handle", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        std::vector<std::thread> threads;
        int bad[4] = {0, 0, 0, 0};
        for (int i = 0; i < 4; ++i) {
            threads.emplace_back([&, i] {
                for (int k = 0; k < 20; ++k)
                    if (plc.read_tag("int1").value.as_int() != -1234) ++bad[i];
            });
        }
        for (auto& t : threads) t.join();
        CHECK(bad[0] + bad[1] + bad[2] + bad[3] == 0);
    });

    run("move_and_close", [] {
        ciplink::Logix a(logix_path);
        a.open();
        ciplink::Logix b = std::move(a);
        CHECK(b.connected());
        b.close();
        CHECK(!b.connected());
        CHECK(!ciplink::version().empty());
    });

    run("controller_info", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        CHECK(plc.get_plc_name() == "SimPLC");
        CHECK(plc.get_plc_info()["keyswitch"].as_string() == "REMOTE RUN");
        CHECK(plc.get_module_info(1)["product_name"].as_string() == "1756-EN2T/D");
        CHECK(plc.tag_table_version().as_array().size() == 5);
        auto plain = plc.read({"udt1.dint", "udt1.real"});
        auto planned = plc.read_planned({"udt1.dint", "udt1.real"});
        auto whole = plc.read_planned({"udt1.dint", "udt1.real"}, {"udt1"});
        CHECK(planned.size() == 2 && planned[0].value == plain[0].value && planned[1].value == plain[1].value);
        CHECK(whole.size() == 2 && whole[0].value == plain[0].value && whole[1].value == plain[1].value);
        CHECK(!plc.check_tag_table());
        CHECK(plc.get_tag_description("dint1").tag == "dint1.@Description");
    });

    run("slc_directory_and_datalog", [] {
        ciplink::Slc slc(slc_path);
        slc.open();
        CHECK(slc.get_processor_type().as_string() == "1747-L552");
        CHECK(slc.get_file_directory()["N7"]["elements"].as_int() > 0);
        CHECK(slc.get_datalog_queue(2, 1)[0].as_string() == "2026/10/19,10:00:00,1,2");
        expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] {
            bool b = false;
            ciplink::detail::check(ciplink_check_tag_table(slc.handle(), &b));
        });
    });

    run("raw_send", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        // Get Attribute Single of the identity's product code; the reply frame ends with 8e 00 00 00 a6 00
        const std::vector<uint8_t> request = {0x0e, 0x03, 0x20, 0x01, 0x24, 0x01, 0x30, 0x03};
        const std::vector<uint8_t> tail = {0x8e, 0x00, 0x00, 0x00, 0xa6, 0x00};
        auto ends_with_tail = [&](const std::vector<uint8_t>& f) {
            return f.size() > tail.size() && std::equal(tail.begin(), tail.end(), f.end() - tail.size());
        };
        auto u = plc.send_unconnected(request);
        CHECK(u.size() > 24 && u[0] == 0x6f && ends_with_tail(u));
        auto c = plc.send_connected(request);
        CHECK(c.size() > 24 && c[0] == 0x70 && ends_with_tail(c));
        ciplink::Slc slc(slc_path);
        slc.open();
        CHECK(slc.send_unconnected(request)[0] == 0x6f);
        plc.close();
        expect_error(CIPLINK_STATUS_COMM, [&] { plc.send_unconnected(request); });
    });

    run("connection_size_and_socket_timeout", [] {
        ciplink::Logix plc(logix_path);
        CHECK(plc.connection_size() == 4000);
        plc.set_connection_size(500);
        CHECK(plc.connection_size() == 500);
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { plc.set_connection_size(0); });
        plc.open();
        CHECK(plc.read_tag("big_ary{2000}").value.as_array().size() == 2000);
        expect_error(CIPLINK_STATUS_REQUEST, [&] { plc.set_connection_size(4000); });
        plc.close();
        plc.set_connection_size(4000);
        CHECK(plc.connection_size() == 4000);

        CHECK(plc.socket_timeout() == 5.0);
        plc.set_socket_timeout(std::nullopt);
        CHECK(!plc.socket_timeout());
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { plc.set_socket_timeout(0.0); });
        plc.open();
        plc.set_socket_timeout(2.5);
        CHECK(plc.socket_timeout() == 2.5);
        CHECK(plc.read_tag("dint1"));
    });

    run("tag_list_program_cache_filter", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        auto program = ciplink::parse_json(plc.tag_list_json(std::string("MainProgram"), false));
        CHECK(program.as_array().size() > 0);
        bool all_program = true;
        for (auto& t : program.as_array())
            all_program = all_program && t["tag_name"].as_string().rfind("Program:MainProgram.", 0) == 0;
        CHECK(all_program);
        CHECK(ciplink::parse_json(plc.tags_json())["dint1"]["data_type"].as_string() == "DINT");
        auto filtered = ciplink::parse_json(plc.tag_list_json(std::nullopt, false, "dint"));
        bool all_dint = filtered.as_array().size() > 0;
        for (auto& t : filtered.as_array()) all_dint = all_dint && t["tag_name"].as_string().rfind("dint", 0) == 0;
        CHECK(all_dint);
        plc.tag_list_json(std::string("MainProgram"), true);
        bool replaced = true;
        Value cached = ciplink::parse_json(plc.tags_json());
        for (auto& kv : cached.as_struct())
            replaced = replaced && kv.first.rfind("Program:MainProgram.", 0) == 0;
        CHECK(replaced && cached.as_struct().size() > 0);
    });

    run("authenticate_metadata_with_credentials", [] {
        auto cert = fixture_bytes("certificate");
        auto key = fixture_bytes("key");
        CHECK(!cert.empty() && !key.empty());
        ciplink::Logix plc(logix_path);
        plc.open();
        auto t = plc.authenticate_metadata(cert, key);
        CHECK(t && t.value.as_bool() && t.tag == "metadata_authentication");
        CHECK(plc.authenticate_metadata());
        std::vector<uint8_t> short_key(key.begin(), key.begin() + 10);
        expect_error(CIPLINK_STATUS_REQUEST, [&] { plc.authenticate_metadata(cert, short_key); });
        expect_error(CIPLINK_STATUS_REQUEST, [&] { plc.authenticate_metadata({}, {}); });
    });

    run("trend_samples_tags_until_closed", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        ciplink::Trend trend = plc.trend({"sint1", "uint1", "real1", "timer1.EN"}, 5);
        auto pens = trend.pens();
        CHECK(pens.size() == 4 && pens[1].tag == "uint1" && pens[3].type == "BOOL");
        CHECK(trend.running());
        std::vector<ciplink::TrendSample> samples;
        for (int i = 0; i < 400 && samples.size() < 2; ++i) {
            auto batch = trend.read();
            samples.insert(samples.end(), batch.begin(), batch.end());
            std::this_thread::sleep_for(std::chrono::milliseconds(5));
        }
        CHECK(samples.size() >= 2);
        if (samples.size() >= 2) {
            CHECK(samples[0].values.size() == 4);
            CHECK(samples[0].values[0].as_int() == 100);
            CHECK(samples[0].values[1].as_int() == 60000);
            CHECK(samples[0].values[2] == plc.read_tag("real1").value);  // an earlier test writes it
            CHECK(samples[0].values[3].as_bool());
            CHECK(samples[0].timestamp_us == trend.start_time_us() + samples[0].elapsed_us);
            CHECK(std::llabs(int64_t(samples[1].elapsed_us - samples[0].elapsed_us) - 5000) < 128);
        }
        trend.close();
        CHECK(!trend.running());
        CHECK(!trend.error());
        expect_error(CIPLINK_STATUS_REQUEST, [&] { plc.trend({"lint1"}); });
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { plc.trend({"dint1"}, 0); });
    });

    run("browse_ports_slots_and_network", [] {
        ciplink::Cip cip(logix_path);
        cip.open();
        CHECK(cip.get_identity()["product_name"].as_string() == "1756-SIM/A");
        CHECK(cip.get_identity("bp/1")["product_name"].as_string() == "1756-EN2T/D");
        CHECK(cip.get_app().is_null());  // a controller is no ciplink device
        Value ports = cip.get_ports();
        CHECK(ports[0]["type_name"].as_string() == "Backplane");
        CHECK(ports[0]["nodes"].as_array().size() == 10);
        CHECK(ports[1]["type_name"].as_string() == "EtherNet/IP");
        CHECK(ports[1]["ip"].as_string() == "192.168.1.10");

        Value slots = cip.browse_port("", 1, std::vector<std::string>{"1", "2", "3"}, 2);
        CHECK(slots.as_array().size() == 3);
        CHECK(slots[0]["route"].as_string() == "1/1");
        CHECK(slots[1]["identity"]["product_name"].as_string() == "1756-IB16/A");
        CHECK(slots[2]["identity"].is_null() && slots[2]["error"].is<std::string>());

        Value subnet = cip.browse_port("", 2);  // the port's own addresses: its subnet
        CHECK(subnet.as_array().size() == 254);
        std::vector<std::string> found;
        for (auto& n : subnet.as_array())
            if (!n["identity"].is_null()) found.push_back(n["route"].as_string());
        CHECK(found == std::vector<std::string>{"2/192.168.1.20"});

        size_t seen = 0;
        std::string first;
        cip.scan_port("", 2, [&](const Value& n) {
            ++seen;
            if (n["identity"].is_null()) return true;
            first = n["identity"]["product_name"].as_string();
            return false;
        }, std::nullopt, 4);
        CHECK(first == "1734-AENTR/C");
        CHECK(seen < 254);
        bool thrown = false;
        try {
            cip.scan_port("", 1, [](const Value&) -> bool { throw std::runtime_error("stop"); });
        } catch (const std::runtime_error& e) {
            thrown = std::string(e.what()) == "stop";
        }
        CHECK(thrown);
    });

    run("adapter_serves_its_assemblies_identity_and_app_line", [] {
        ciplink::AdapterConfig config;
        config.inputs = {{100, 8}};
        config.outputs = {{150, 4}};
        config.configs = {{199, 0}};
        config.product_name = "Station";
        config.product_code = 7;
        config.app_name = "Station";
        config.bind = "127.0.0.1";
        config.port = 0;
        config.io_port = 0;
        ciplink::Adapter adapter(config);
        adapter.set_input(100, {1, 2});
        CHECK((adapter.input(100) == std::vector<uint8_t>{1, 2, 0, 0, 0, 0, 0, 0}));
        ciplink::AdapterOutput out = adapter.output(150);
        CHECK(out.data == std::vector<uint8_t>(4, 0) && !out.run);
        CHECK(adapter.config(199).empty());
        CHECK(adapter.next_event(0.05).is_null());
        CHECK(adapter.connections().as_array().empty());
        expect_error(CIPLINK_STATUS_REQUEST, [&] { adapter.set_input(101, {}); });

        adapter.set_detail("station 2");
        ciplink::Cip browser(adapter.address());
        browser.open();
        CHECK(browser.get_identity()["product_name"].as_string() == "Station");
        CHECK(browser.get_app()["summary"].as_string() == "Station \xC2\xB7 station 2 \xC2\xB7 no connection");
        browser.close();

        adapter.stop();
        CHECK(adapter.next_event(1.0).is_null());
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { adapter.input(100); });

        ciplink::AdapterConfig twice;
        twice.inputs = {{100, 8}};
        twice.outputs = {{100, 4}};
        twice.port = 0;
        twice.io_port = 0;
        expect_error(CIPLINK_STATUS_REQUEST, [&] { ciplink::Adapter bad(twice); });

        // no TCP session allowed: a browser is disconnected at once
        ciplink::AdapterConfig closed;
        closed.inputs = {{100, 8}};
        closed.bind = "127.0.0.1";
        closed.port = 0;
        closed.io_port = 0;
        closed.max_sessions = 0;
        closed.idle_timeout = 0;
        ciplink::Adapter full(closed);
        ciplink::Cip refused(full.address());
        expect_error(CIPLINK_STATUS_COMM, [&] { refused.open(); });
    });

    run("tag_server_starts_and_stops", [&] {
        namespace fs = std::filesystem;
        fs::path dir = fs::temp_directory_path() / "ciplink-cpp-server";
        fs::create_directories(dir);
        std::ofstream(dir / "tags.json") << R"({"Speed": "REAL"})";
        std::ofstream(dir / "tagserver.toml") << "[server]\naudit_log = \"\"\npages_file = \"\"\n"
                                                 "[plc.P]\npath = \"192.0.2.1\"\nmock_tags = \"tags.json\"\n"
                                                 "[token.t]\nsecret = \"s\"\n";
        ciplink::Server server((dir / "tagserver.toml").string(), true, std::nullopt, uint16_t(0));
        CHECK(server.address().rfind("127.0.0.1:", 0) == 0);
        server.stop();
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [] { ciplink::Server("no/such/tagserver.toml"); });
    });

    run("async_read_and_write_return_futures", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        auto w = plc.write_async({{"dint_ary[7]", 707}});
        auto r = plc.read_async({"dint_ary[7]", "dint_ary[3]"});
        auto results = r.get();  // queued after the write, so it reads the written value
        CHECK(results.size() == 2 && results[0].value.as_int() == 707 && results[1].value.as_int() == 300);
        CHECK(w.get().at(0));

        ciplink::Logix never_opened(logix_path);
        auto failed = never_opened.read_async({"dint1"});
        expect_error(CIPLINK_STATUS_COMM, [&] { failed.get(); });

        ciplink::Slc slc(slc_path);
        slc.open();
        CHECK(slc.write_async({{"N7:3", 33}}).get().at(0));
        CHECK(slc.read_async({"N7:3"}).get().at(0).value.as_int() == 33);
    });

    run("concurrent_async_callers_get_their_own_results", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        std::atomic<int> bad{0};
        std::vector<std::thread> threads;
        for (int i : {2, 3, 4, 6}) {
            threads.emplace_back([&plc, &bad, i] {
                std::vector<std::future<std::vector<ciplink::Tag>>> pending;
                for (int k = 0; k < 25; ++k) pending.push_back(plc.read_async({"dint_ary[" + std::to_string(i) + "]"}));
                for (auto& f : pending)
                    if (f.get().at(0).value.as_int() != 100 * i) ++bad;
            });
        }
        for (auto& t : threads) t.join();
        CHECK(bad == 0);
    });

    run("subscription_delivers_changes_until_closed", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        std::mutex m;
        std::condition_variable cv;
        std::vector<int64_t> seen;
        int calls = 0;
        bool nested_read_ok = true;
        ciplink::Subscription sub = plc.subscribe(
            {"dint_ary[8]"},
            [&](const std::vector<ciplink::Tag>& changed) {
                bool ok = bool(plc.read_tag("dint_ary[2]"));  // a callback may call the driver
                std::lock_guard<std::mutex> lock(m);
                ++calls;
                nested_read_ok = nested_read_ok && ok;
                for (auto& t : changed)
                    if (t) seen.push_back(t.value.as_int());
                cv.notify_all();
            },
            0.02);
        auto saw = [&](int64_t v) {
            std::unique_lock<std::mutex> lock(m);
            return cv.wait_for(lock, std::chrono::seconds(5),
                               [&] { return std::find(seen.begin(), seen.end(), v) != seen.end(); });
        };
        CHECK(saw(800));
        plc.write_tag("dint_ary[8]", 888);
        CHECK(saw(888));
        sub.close();
        int before = 0;
        {
            std::lock_guard<std::mutex> lock(m);
            before = calls;
            CHECK(nested_read_ok);
        }
        plc.write_tag("dint_ary[8]", 889);
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
        std::lock_guard<std::mutex> lock(m);
        CHECK(calls == before);
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { plc.subscribe({"dint1"}, [](auto&) {}, 0); });
    });

    run("pull_subscription_gives_batches_until_the_driver_closes", [] {
        ciplink::Logix plc(logix_path);
        plc.open();
        ciplink::Subscription sub = plc.subscribe_pull({"dint_ary[4]", "int1"}, 0.02);
        auto first = sub.next(5000);
        CHECK(first && first->tags.size() == 2 && first->tags[0].value.as_int() == 400 && first->dropped == 0);
        CHECK(!sub.next(0));  // nothing changed
        plc.write_tag("dint_ary[4]", 441);
        bool seen = false;
        for (int i = 0; i < 100 && !seen; ++i) {
            auto batch = sub.next(5000);
            if (batch)
                for (auto& t : batch->tags) seen = seen || (t.tag == "dint_ary[4]" && t.value.as_int() == 441);
        }
        CHECK(seen);
        plc.write_tag("dint_ary[4]", 400);
        plc.close();
        expect_error(CIPLINK_STATUS_COMM, [&] {
            while (sub.next(-1)) {
            }
        });
        ciplink::Logix other(logix_path);
        ciplink::Subscription callback_sub = other.subscribe({"dint1"}, [](auto&) {});
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { callback_sub.next(0); });
    });

    run("log_callback_gets_the_hex_dump_until_removed", [] {
        std::mutex m;
        std::condition_variable cv;
        std::vector<std::string> lines;
        ciplink::set_log_callback(
            [&](CiplinkLogLevel level, const std::string& target, const std::string& message) {
                std::lock_guard<std::mutex> lock(m);
                if (level == CIPLINK_LOG_LEVEL_DEBUG && target == "ciplink::traffic") lines.push_back(message);
                cv.notify_all();
            },
            CIPLINK_LOG_LEVEL_DEBUG);
        {
            ciplink::Logix plc(logix_path, "{\"hex_dump\": true}");
            plc.open();
            plc.read_tag("dint1");
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(5), [&] {
                for (auto& l : lines)
                    if (l.find(">>>") != std::string::npos && l.find(logix_path) != std::string::npos) return true;
                return false;
            }));
        }
        ciplink::set_log_callback(nullptr);
        size_t count = 0;
        {
            std::lock_guard<std::mutex> lock(m);
            count = lines.size();
        }
        ciplink::Logix plc(logix_path, "{\"hex_dump\": true}");
        plc.open();
        plc.read_tag("dint1");
        std::lock_guard<std::mutex> lock(m);
        CHECK(lines.size() == count);
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [] { ciplink::set_log_callback([](auto, auto&, auto&) {}, CiplinkLogLevel(9)); });
    });

    run("comm_kinds_parse_from_the_c_json", [] {
        auto t = ciplink::Tag::from(ciplink::parse_json(
            R"({"tag":"a","value":null,"type":null,"error":{"message":"m","kind":"comm","status":null,"ext":null,"comm":"timeout"}})"));
        CHECK(t.error && t.error->kind == "comm" && t.error->comm == std::optional<std::string>("timeout"));
        auto nf = ciplink::Tag::from(ciplink::parse_json(
            R"({"tag":"a","value":null,"type":null,"error":{"message":"m","kind":"not_found","status":null,"ext":null,"comm":null}})"));
        CHECK(nf.error && !nf.error->comm);
        auto e = ciplink::ConnectionEvent::from_json(
            R"({"event":"reconnecting","attempt":2,"delay":0.2,"error":"x","comm":"refused"})");
        CHECK(e.comm == std::optional<std::string>("refused") && e.attempt == 2);
        CHECK(!ciplink::ConnectionEvent::from_json(R"({"event":"connected"})").comm);
    });

    run("connection_events_and_state", [] {
        ciplink::Logix plc(logix_path);
        std::mutex m;
        std::condition_variable cv;
        std::vector<std::string> events;
        plc.on_connection([&](const ciplink::ConnectionEvent& e) {
            std::lock_guard<std::mutex> lock(m);
            events.push_back(e.event);
            cv.notify_all();
        });
        CHECK(plc.connection_state() == ciplink::ConnectionState::Closed);
        plc.open();
        {
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(5), [&] { return !events.empty(); }));
            CHECK(events.size() == 1 && events[0] == "connected");
        }
        CHECK(plc.connection_state() == ciplink::ConnectionState::Connected);
        plc.close();
        CHECK(plc.connection_state() == ciplink::ConnectionState::Closed);
        plc.on_connection(nullptr);
        plc.open();
        std::this_thread::sleep_for(std::chrono::milliseconds(50));
        {
            std::lock_guard<std::mutex> lock(m);
            CHECK(events.size() == 1);
        }
        ciplink::Cip cip(logix_path);
        expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] { cip.on_connection([](const ciplink::ConnectionEvent&) {}); });
        // a reconnecting event carries why the link is down
        auto e = ciplink::ConnectionEvent::from_json(
            "{\"event\":\"reconnecting\",\"attempt\":2,\"delay\":0.2,\"error\":\"reconnect refused by the target\"}");
        CHECK(e.event == "reconnecting" && e.attempt == 2 && e.delay == 0.2);
        CHECK(e.error == "reconnect refused by the target");
    });

    run("queue_limit_option", [] {
        ciplink::Logix plc(logix_path, "{\"max_queue\": 1, \"request_deadline\": 5}");
        plc.open();
        CHECK(plc.read_async({"dint1"}).get().at(0));
        // 0 would refuse every request, open() included
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [] { ciplink::Logix bad(logix_path, "{\"max_queue\": 0}"); });
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [] { ciplink::Logix bad(logix_path, "{\"request_deadline\": 0}"); });
    });

    run("stats_count_requests_a_timeout_and_a_reconnect", [] {
        // the Logix simulator reads its commands from this file (build_and_test.sh)
        const char* commands = std::getenv("CIPLINK_TEST_LOGIX_COMMANDS");
        ciplink::Logix plc(logix_path, "{\"socket_timeout\": 0.3, \"reconnect_min\": 0.02}");
        std::mutex m;
        std::condition_variable cv;
        std::vector<std::optional<std::string>> lost;  // the comm kind of each disconnected event
        plc.on_connection([&](const ciplink::ConnectionEvent& e) {
            std::lock_guard<std::mutex> lock(m);
            if (e.event == "disconnected") lost.push_back(e.comm);
            cv.notify_all();
        });
        plc.open();
        CHECK(plc.read_tag("dint1"));
        ciplink::SessionStats s = plc.stats();
        CHECK(s.state == ciplink::ConnectionState::Connected);
        CHECK(s.requests > 0 && s.replies == s.requests && s.bytes_sent > 0);
        CHECK(s.rtt_avg && s.rtt_max && *s.rtt_avg <= *s.rtt_max);
        CHECK(s.errors == 0 && s.reconnects == 0 && !s.last_error && !s.oldest_queued);
        if (!commands) {
            std::cerr << "CIPLINK_TEST_LOGIX_COMMANDS not set: fault part skipped\n";
            return;
        }
        std::ofstream(commands, std::ios::app) << "{\"cmd\": \"fault\", \"fault\": {\"drop_replies\": 1}}\n";
        // reads succeed until the simulator takes the command; the next one times out and the link reconnects
        auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
        while (plc.stats().errors == 0 && std::chrono::steady_clock::now() < deadline) {
            try {
                plc.read_tag("dint1");
            } catch (const ciplink::Error&) {
            }
        }
        s = plc.stats();
        CHECK(s.errors == 1 && s.timeouts == 1 && s.last_error && s.last_error_time && s.last_reconnect_cause);
        while (plc.stats().reconnects == 0 && std::chrono::steady_clock::now() < deadline) {
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
        CHECK(plc.stats().reconnects == 1);
        {
            // the event of the drop carries its kind, from the C ABI's JSON
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(5), [&] { return !lost.empty(); }));
            CHECK(lost.size() == 1 && lost[0] == std::optional<std::string>("timeout"));
        }
        plc.on_connection(nullptr);
        plc.reset_stats();
        CHECK(plc.stats().requests == 0 && plc.stats().reconnects == 0);
        ciplink::Cip cip(logix_path);
        expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] { cip.stats(); });
        auto parsed = ciplink::SessionStats::from_json(
            "{\"state\":\"reconnecting\",\"crc_errors\":2,\"rtt_last\":null,\"last_error\":\"x\"}");
        CHECK(parsed.state == ciplink::ConnectionState::Reconnecting && parsed.crc_errors == 2);
        CHECK(!parsed.rtt_last && parsed.last_error == std::string("x"));
    });

    run("a_queued_request_is_cancelled_and_one_in_flight_finishes", [] {
        const char* commands = std::getenv("CIPLINK_TEST_LOGIX_COMMANDS");
        if (!commands) {
            std::cerr << "CIPLINK_TEST_LOGIX_COMMANDS not set: skipped\n";
            return;
        }
        ciplink::Logix plc(logix_path);
        plc.open();
        int64_t before_value = plc.read_tag("dint_ary[9]").value.as_int();
        // a long hold, so queueing and cancelling the write fits in it even on a slow machine
        std::ofstream(commands, std::ios::app) << "{\"cmd\": \"fault\", \"fault\": {\"delay_ms\": 2000}}\n";
        // the simulator takes the command when it gets to it: wait until replies come back delayed
        auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(10);
        while (std::chrono::steady_clock::now() < deadline) {
            plc.read_tag("dint1");
            auto rtt = plc.stats().rtt_last;
            if (rtt && *rtt >= 1.5) break;
        }
        uint64_t sent = plc.stats().requests;
        ciplink::Request r = plc.read_request({"dint1"});
        while (plc.stats().requests == sent && std::chrono::steady_clock::now() < deadline) std::this_thread::yield();
        // the read is in flight (held by the delay), so the write waits in the queue behind it
        ciplink::Request w = plc.write_request({{"dint_ary[9]", before_value + 1}});
        CHECK(!r.cancel());
        CHECK(w.cancel());
        CHECK(!w.cancel());
        expect_error(CIPLINK_STATUS_CANCELLED, [&] { w.get(); });
        CHECK(r.get().at(0));
        std::ofstream(commands, std::ios::app) << "{\"cmd\": \"clear_faults\"}\n";
        CHECK(plc.read_tag("dint_ary[9]").value.as_int() == before_value);
    });

    run("close_and_destroy_settle_pending_futures", [] {
        std::vector<std::future<std::vector<ciplink::Tag>>> pending;
        {
            ciplink::Logix plc(logix_path);
            plc.open();
            for (int k = 0; k < 20; ++k) pending.push_back(plc.read_async({"dint1"}));
            plc.close();
            plc.open();
            for (int k = 0; k < 20; ++k) pending.push_back(plc.read_async({"dint1"}));
        }  // destroyed with requests queued: they fail with "driver closed"
        int ok = 0, closed = 0;
        for (auto& f : pending) {
            CHECK(f.wait_for(std::chrono::seconds(0)) == std::future_status::ready);
            try {
                f.get();
                ++ok;
            } catch (const ciplink::Error& e) {
                if (e.status() == CIPLINK_STATUS_COMM) ++closed;
            }
        }
        CHECK(ok + closed == 40);
    });

    if (!modbus_map.empty()) {
        run("modbus_reads_map_tags_and_plain_addresses", [] {
            for (const std::string& path :
                 {"tcp://127.0.0.1:" + modbus_tcp_port, "rtu+tcp://127.0.0.1:" + modbus_rtu_port}) {
                ciplink::Modbus mb(path, modbus_options());
                mb.open();
                CHECK(mb.connected());
                auto r = mb.read({"Pump1_Speed", "Totals", "Recipe", "Tank_Level", "Pump1_Fault", "hr0", "Nope"});
                CHECK(std::fabs(r[0].value.as_double() - 123.456) < 1e-4);
                CHECK(r[0].type && *r[0].type == "REAL");
                CHECK(r[1].value[3].as_int() == 140);
                CHECK(r[2].value.as_string() == "MIX-A");
                CHECK(std::fabs(r[3].value.as_double() - 52.3) < 1e-9);
                CHECK(r[4].value.as_bool());
                CHECK(r[5].value.as_int() == 59769);
                CHECK(!r[6] && r[6].error && r[6].error->kind == "not_found");
                mb.close();
                CHECK(!mb.connected());
            }
        });

        run("modbus_writes_coils_registers_and_a_register_bit", [] {
            ciplink::Modbus mb("tcp://127.0.0.1:" + modbus_tcp_port, modbus_options());
            mb.open();
            auto w = mb.write({{"Totals[2]", 77}, {"Horn", true}, {"hr700:float64:dcba", 2.25}, {"co40", true}});
            for (auto& t : w) CHECK(!t.error);
            ciplink::Tag ro = mb.write_tag("Drive_Status", 1);
            CHECK(ro.error && ro.error->kind == "access");
            CHECK(mb.write_tag("Pump1_Fault", true).error.has_value());  // a discrete input
            auto r = mb.read({"Totals[2]", "Horn", "hr700:float64:dcba", "co40", "hr301"});
            CHECK(r[0].value.as_int() == 77);
            CHECK(r[1].value.as_bool());
            CHECK(r[2].value.as_double() == 2.25);
            CHECK(r[3].value.as_bool());
            CHECK((r[4].value.as_int() & 0x10) == 0x10);
        });

        run("modbus_tags_device_info_and_send_pdu", [] {
            ciplink::Modbus mb("rtu+tcp://127.0.0.1:" + modbus_rtu_port, modbus_options());
            mb.open();
            Value tags = mb.tags();
            CHECK(tags.as_array().size() == 10);
            CHECK(tags[0]["name"].as_string() == "Pump1_Speed");
            CHECK(tags[0]["description"].as_string() == "Pump 1 speed setpoint");
            CHECK(tags[0]["order"].as_string() == "CDAB");
            CHECK(tags[3]["cip_type"].as_string() == "LREAL");
            Value info = mb.device_info();
            CHECK(info["vendor_name"].as_string() == "ciplink");
            CHECK(info["product_name"].as_string() == "ciplink-sim Modbus");
            CHECK(info["vendor_url"].is_null());
            expect_error(CIPLINK_STATUS_RESPONSE, [&] { mb.device_info(2); });  // unit 2 has no FC43
            auto reply = mb.send_pdu({3, 0, 0, 0, 1});
            CHECK((reply == std::vector<uint8_t>{3, 2, 0xE9, 0x79}));
            expect_error(CIPLINK_STATUS_RESPONSE, [&] { mb.send_pdu({3, 0x01, 0xF4, 0, 1}); });  // a hole
        });

        run("modbus_async_subscription_and_connection_events", [] {
            ciplink::Modbus mb("tcp://127.0.0.1:" + modbus_tcp_port, modbus_options());
            std::mutex m;
            std::condition_variable cv;
            std::vector<std::string> events;
            std::vector<bool> seen;
            mb.on_connection([&](const ciplink::ConnectionEvent& e) {
                std::lock_guard<std::mutex> lock(m);
                events.push_back(e.event);
                cv.notify_all();
            });
            mb.open();
            auto w = mb.write_async({{"co50", false}});
            auto r = mb.read_async({"co50", "Pump1_Speed"});
            CHECK(!w.get()[0].error);
            CHECK(r.get()[0].value.as_bool() == false);
            ciplink::Subscription sub = mb.subscribe(
                {"co50"},
                [&](const std::vector<ciplink::Tag>& changed) {
                    std::lock_guard<std::mutex> lock(m);
                    for (auto& t : changed)
                        if (t) seen.push_back(t.value.as_bool());
                    cv.notify_all();
                },
                0.02);
            auto saw = [&](bool v) {
                std::unique_lock<std::mutex> lock(m);
                return cv.wait_for(lock, std::chrono::seconds(5),
                                   [&] { return std::find(seen.begin(), seen.end(), v) != seen.end(); });
            };
            CHECK(saw(false));
            mb.write_tag("co50", true);
            CHECK(saw(true));
            sub.close();
            {
                std::unique_lock<std::mutex> lock(m);
                CHECK(cv.wait_for(lock, std::chrono::seconds(5), [&] { return !events.empty(); }));
                CHECK(!events.empty() && events[0] == "connected");
            }
            CHECK(mb.connection_state() == ciplink::ConnectionState::Connected);
            mb.close();
            CHECK(mb.connection_state() == ciplink::ConnectionState::Closed);
            mb.on_connection(nullptr);
        });

        run("modbus_rejects_cip_calls_and_bad_options", [] {
            ciplink::Modbus mb("tcp://127.0.0.1:" + modbus_tcp_port);
            expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] { mb.get_identity(); });
            expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] { mb.connection_size(); });
            CHECK(mb.socket_timeout() && *mb.socket_timeout() == 1.0);
            expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { mb.set_socket_timeout(std::nullopt); });
            CHECK(mb.tags().as_array().empty());
            expect_error(CIPLINK_STATUS_INVALID_ARGUMENT,
                         [] { ciplink::Modbus("tcp://127.0.0.1", "{\"word_order\":\"XYZW\"}"); });
            expect_error(CIPLINK_STATUS_REQUEST, [] { ciplink::Modbus("udp://127.0.0.1"); });
        });
    }
    run_s7plus_tests();
    run_s7_tests();
    run_opcua_tests();

    std::cout << checks << " checks, " << failures << " failures\n";
    return failures == 0 ? 0 : 1;
}
