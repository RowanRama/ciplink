// Tests of ciplink::S7 (classic S7comm) against the S7 simulator (tools/sim/example_s7.json), included by
// test_ciplink.cpp after its helpers. They run when CIPLINK_TEST_S7 is "127.0.0.1:PORT" of that simulator;
// build_and_test.sh sets it.

namespace {

void run_s7_tests() {
    const char* env = std::getenv("CIPLINK_TEST_S7");
    if (!env || !*env) {
        std::cout << "skip s7 (CIPLINK_TEST_S7 is not set)\n";
        return;
    }
    const std::string path = env;

    run("s7_read_write", [&] {
        ciplink::S7 plc(path, "{\"reconnect\": false, \"keep_alive\": null}");
        CHECK(plc.pdu_size() == 0);
        plc.open();
        CHECK(plc.connected());
        CHECK(plc.pdu_size() == 480);
        auto r = plc.read({"DB1.DBD0:REAL", "DB1.DBW4:INT", "DB1.DBB6:STRING[10]", "MW10", "I0.1", "DB9.DBW0"});
        CHECK(r.size() == 6);
        CHECK(r[0] && r[0].value.as_double() == 1.5 && r[0].type == std::string("REAL"));
        CHECK(r[1].value.as_int() == -300);
        CHECK(r[2].value.as_string() == "abc");
        CHECK(r[3].value.as_int() == 7 && r[3].type == std::string("WORD"));
        CHECK(r[4].value.as_bool());
        CHECK(!r[5] && r[5].error && r[5].error->kind == "not_found");
        CHECK(plc.write_tag("DB1.DBD100:DINT", -42));
        CHECK(plc.read_tag("DB1.DBD100:DINT").value.as_int() == -42);
        auto w = plc.write({{"MW30", 5}, {"MW32", "x"}, {"DB1.DBW120:INT{2}", Array{1, 2}}});
        CHECK(w[0] && w[1].error && w[1].error->kind == "bad_value" && w[2]);
        auto arr = plc.read_tag("DB1.DBW120:INT{2}").value.as_array();
        CHECK(arr.size() == 2 && arr[1].as_int() == 2);
        CHECK(plc.write_tag("DB1.DBB140:STRING[8]", "hey"));
        CHECK(plc.read_tag("DB1.DBB140:STRING[8]").value.as_string() == "hey");
        CHECK(plc.write_tag("DB1.DBB150:CHAR", 'q'));
        CHECK(plc.read_tag("DB1.DBB150:CHAR").value.as_string() == "q");
        auto cpu = plc.plc_info();
        CHECK(cpu["order_number"].as_string() == "6ES7 000-0SIM0-0AB0");
        CHECK(cpu["firmware"].as_string() == "V3.2.6");
        CHECK(cpu["pdu_size"].as_int() == 480);
        expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] { plc.get_identity(); });
        expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] { plc.connection_size(); });
        CHECK(plc.socket_timeout() && *plc.socket_timeout() == 5.0);
        expect_error(CIPLINK_STATUS_INVALID_ARGUMENT, [&] { plc.set_socket_timeout(std::nullopt); });
        expect_error(CIPLINK_STATUS_REQUEST, [] { ciplink::S7("127.0.0.1", "{\"slot\": 99}"); });
    });

    run("s7_async_subscribe_and_events", [&] {
        // declared before the driver, so they outlive its callbacks
        std::mutex m;
        std::condition_variable cv;
        std::vector<std::string> events;
        std::vector<int64_t> seen;
        ciplink::S7 plc(path, "{\"keep_alive\": 1}");
        plc.on_connection([&](const ciplink::ConnectionEvent& e) {
            std::lock_guard<std::mutex> lock(m);
            events.push_back(e.event);
            cv.notify_all();
        });
        plc.open();
        CHECK(plc.connection_state() == ciplink::ConnectionState::Connected);
        {
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(5), [&] { return !events.empty(); }));
            CHECK(!events.empty() && events[0] == "connected");
        }
        auto a = plc.read_async({"MW10"});
        auto b = plc.write_async({{"MW40", 5}});
        CHECK(a.get().at(0).value.as_int() == 7);
        CHECK(b.get().at(0));
        auto sub = plc.subscribe({"MW40"}, [&](const std::vector<ciplink::Tag>& changes) {
            std::lock_guard<std::mutex> lock(m);
            for (auto& t : changes)
                if (t) seen.push_back(t.value.as_int());
            cv.notify_all();
        }, 0.05);
        {
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(5), [&] { return !seen.empty(); }));
        }
        plc.write_tag("MW40", 6);
        {
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(5), [&] { return !seen.empty() && seen.back() == 6; }));
            CHECK(!seen.empty() && seen.front() == 5);
        }
        sub.close();
        ciplink::Request r = plc.read_request({"MW10"});
        CHECK(r.get().at(0).value.as_int() == 7);
        CHECK(!r.cancel());  // already done
        CHECK(plc.write_request({{"MW40", 8}}).get().at(0));
        auto pull = plc.subscribe_pull({"MW40"}, 0.05);
        auto batch = pull.next(5000);
        CHECK(batch && batch->tags.size() == 1 && batch->tags[0].value.as_int() == 8);
        pull.close();
        CHECK(plc.stats().requests >= 3);
        plc.close();
        CHECK(plc.connection_state() == ciplink::ConnectionState::Closed);
    });
}

}  // namespace
