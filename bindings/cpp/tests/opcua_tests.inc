// Tests of ciplink::OpcUa against the OPC UA simulator (tools/sim/example_opcua.json), included by test_ciplink.cpp
// after its helpers. They run when CIPLINK_TEST_OPCUA is the simulator's endpoint URL; build_and_test.sh sets it.
// The simulator's variables are in namespace 2 ("ns=2;s=Line1.Speed").

namespace {

void run_opcua_tests() {
    const char* env = std::getenv("CIPLINK_TEST_OPCUA");
    if (!env || !*env) {
        std::cout << "skip opcua (CIPLINK_TEST_OPCUA is not set)\n";
        return;
    }
    const std::string url = env;

    run("opcua_read_write_browse", [&] {
        ciplink::OpcUa ua(url, "{\"timeout\": 5}");
        ua.open();
        CHECK(ua.connected());
        auto r = ua.read({"ns=2;s=Line1.Speed", "ns=2;s=Line1.Recipe", "ns=2;s=No.Such", "bad id"});
        CHECK(r.size() == 4);
        CHECK(r[0] && r[0].value.as_double() == 1.5 && r[0].type == std::string("Double"));
        CHECK(r[1] && r[1].value.as_array().size() == 3 && r[1].type == std::string("Int16[3]"));
        CHECK(!r[2] && r[2].error && r[2].error->kind == "not_found");
        CHECK(!r[3] && r[3].error && r[3].error->kind == "bad_request");
        CHECK(ua.write_tag("ns=2;s=Line1.Name", "Mix7"));
        CHECK(ua.read_tag("ns=2;s=Line1.Name").value.as_string() == "Mix7");
        auto w = ua.write({{"ns=2;s=Line1.Count", 42}, {"ns=2;s=Line1.Locked", 1}});
        CHECK(w[0] && w[1].error && w[1].error->kind == "access");
        CHECK(ua.read_tag("ns=2;s=Line1.Count").value.as_int() == 42);

        bool found = false;
        Value children = ua.browse("ns=2;s=Line1");
        for (auto& n : children.as_array())
            found = found || (n["browse_name"].as_string() == "Speed" && n["data_type"].as_string() == "Double");
        CHECK(found);
        expect_error(CIPLINK_STATUS_UNSUPPORTED, [&] { ua.connection_size(); });
        expect_error(CIPLINK_STATUS_REQUEST, [] { ciplink::OpcUa bad("192.0.2.1:4840"); });
    });

    run("opcua_identity_and_security", [&] {
        ciplink::OpcUa user(url, "{\"username\": \"operator\", \"password\": \"secret\", \"timeout\": 5, "
                                 "\"security_policy\": \"Basic256Sha256\", \"security_mode\": \"SignAndEncrypt\", "
                                 "\"trust_server_certs\": true}");
        user.open();
        CHECK(user.read_tag("ns=2;s=Line1.Running").value.as_bool());
        ciplink::OpcUa wrong(url, "{\"username\": \"operator\", \"password\": \"nope\", \"reconnect\": false}");
        expect_error(CIPLINK_STATUS_COMM, [&] { wrong.open(); });
    });

    run("opcua_subscribe", [&] {
        // declared before the driver, so they outlive its callbacks
        std::mutex m;
        std::condition_variable cv;
        std::vector<int64_t> seen;
        ciplink::OpcUa ua(url);
        ua.open();
        CHECK(ua.write_tag("ns=2;s=Line1.Count", 5));
        auto sub = ua.subscribe({"ns=2;s=Line1.Count"}, [&](const std::vector<ciplink::Tag>& changes) {
            std::lock_guard<std::mutex> lock(m);
            for (auto& t : changes)
                if (t) seen.push_back(t.value.as_int());
            cv.notify_all();
        }, 0.05);
        {
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(10), [&] { return !seen.empty(); }));
            CHECK(!seen.empty() && seen.front() == 5);
        }
        auto f = ua.write_async({{"ns=2;s=Line1.Count", 6}});
        CHECK(f.get().at(0));
        {
            std::unique_lock<std::mutex> lock(m);
            CHECK(cv.wait_for(lock, std::chrono::seconds(10), [&] { return !seen.empty() && seen.back() == 6; }));
        }
        sub.close();
        ciplink::Request r = ua.read_request({"ns=2;s=Line1.Count"});
        CHECK(r.get().at(0).value.as_int() == 6);
        CHECK(!r.cancel());  // already done
        CHECK(ua.write_request({{"ns=2;s=Line1.Count", 7}}).get().at(0));
        auto pull = ua.subscribe_pull({"ns=2;s=Line1.Count"}, 0.05);
        auto batch = pull.next(10000);
        CHECK(batch && batch->tags.size() == 1 && batch->tags[0].value.as_int() == 7);
        pull.close();
        ua.close();
        CHECK(ua.connection_state() == ciplink::ConnectionState::Closed);
    });
}

}  // namespace
