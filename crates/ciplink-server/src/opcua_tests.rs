//! The OPC UA server against the fake PLC, through async-opcua's client: browse, read, write (allowed and
//! refused), monitored items, quality on a lost connection, and the polling following the OPC UA demand.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ciplink::Value;
use opcua::client::{Client, ClientBuilder, DataChangeCallback, IdentityToken, Session};
use opcua::crypto::SecurityPolicy;
use opcua::types::{
    AttributeId, BrowseDescription, BrowseDirection, BrowseResultMask, DataChangeFilter,
    DataChangeTrigger, DataTypeId, DataValue, ExtensionObject, MessageSecurityMode,
    MonitoredItemCreateRequest, MonitoringMode, MonitoringParameters, NodeId, ObjectId,
    ReadValueId, ReferenceTypeId, StatusCode, TimestampsToReturn, Variant, WriteValue,
};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::testing::{Make, TempDir, TestServer, atomic, audit_lines};

const WRITABLE: &str = "[[plc.PLC1.rule]]\nmatch = \"Speed*\"\nwritable = true\n";
/// The Speed tags polled every 2 s only: a Read straight after a write comes long before the next poll.
const SLOW: &str = "[[plc.PLC1.group]]\nname = \"slow\"\nrate_ms = 2000\nmatch = [\"Speed*\"]\n";

fn server(opcua: &str) -> TestServer {
    // ops may write every tag by its pattern, so only the tag settings refuse its writes
    let lines = format!(
        "grace_s = 0\n\n[token.ops]\nsecret = \"ops\"\nwrite = [\"PLC1/*\"]\n\n[opcua]\nport = 0\n{opcua}\n"
    );
    Make {
        server: &lines,
        extra: WRITABLE,
        ..Make::default()
    }
    .start(|f| crate::testing::plant(&mut f["PLC1"].lock()))
}

/// Polls `cond` until it gives a value; panics after 10 s.
async fn eventually<T>(mut cond: impl AsyncFnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = cond().await {
            return value;
        }
        assert!(Instant::now() < end, "condition not met");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct Ua {
    session: Arc<Session>,
    ns: u16,
    _client: Client,
}

fn client(server: &TestServer, keypair: bool) -> Client {
    ClientBuilder::new()
        .application_name("ciplink test client")
        .application_uri("urn:ciplink-test-client")
        .pki_dir(server.dir.path().join("client-pki"))
        .create_sample_keypair(keypair)
        .trust_server_certs(true)
        .session_retry_limit(0)
        .client()
        .unwrap()
}

async fn connect(server: &TestServer, policy: SecurityPolicy, identity: IdentityToken) -> Ua {
    let addr = server.handle.opcua_addr().unwrap();
    let secure = policy != SecurityPolicy::None;
    let mut client = client(server, secure);
    let mode = if secure {
        MessageSecurityMode::SignAndEncrypt
    } else {
        MessageSecurityMode::None
    };
    let url = format!("opc.tcp://{addr}/");
    let (session, event_loop) = client
        .connect_to_matching_endpoint((url.as_str(), policy.to_str(), mode), identity)
        .await
        .unwrap();
    event_loop.spawn();
    assert!(session.wait_for_connection().await);
    let ns = session.get_namespace_index(NAMESPACE_URI).await.unwrap();
    Ua {
        session,
        ns,
        _client: client,
    }
}

fn user(name: &str, secret: &str) -> IdentityToken {
    IdentityToken::UserName(name.into(), secret.into())
}

impl Ua {
    fn id(&self, name: &str) -> NodeId {
        NodeId::new(self.ns, name)
    }

    /// The browse names of a node's children (forward hierarchical references), sorted.
    async fn children(&self, node: NodeId) -> Vec<String> {
        let results = self
            .session
            .browse(
                &[BrowseDescription {
                    node_id: node,
                    browse_direction: BrowseDirection::Forward,
                    reference_type_id: ReferenceTypeId::HierarchicalReferences.into(),
                    include_subtypes: true,
                    node_class_mask: 0,
                    result_mask: BrowseResultMask::All as u32,
                }],
                1000,
                None,
            )
            .await
            .unwrap();
        let mut names = results[0]
            .references
            .iter()
            .flatten()
            .map(|r| r.browse_name.name.to_string())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    async fn read(&self, name: &str) -> DataValue {
        self.read_attribute(name, AttributeId::Value).await
    }

    async fn read_attribute(&self, name: &str, attribute: AttributeId) -> DataValue {
        let read = ReadValueId {
            node_id: self.id(name),
            attribute_id: attribute as u32,
            ..Default::default()
        };
        self.session
            .read(&[read], TimestampsToReturn::Both, 0.0)
            .await
            .unwrap()
            .remove(0)
    }

    async fn write(&self, name: &str, value: impl Into<Variant>) -> StatusCode {
        self.write_range(name, NumericRange::None, value).await
    }

    /// Writes with an index range.
    async fn write_range(
        &self,
        name: &str,
        range: NumericRange,
        value: impl Into<Variant>,
    ) -> StatusCode {
        let write = WriteValue {
            node_id: self.id(name),
            attribute_id: AttributeId::Value as u32,
            index_range: range,
            value: DataValue::value_only(value.into()),
        };
        self.session.write(&[write]).await.unwrap()[0]
    }

    /// Monitors a tag; its data changes go to the receiver. Returns the subscription and the item IDs.
    async fn monitor(&self, name: &str) -> (u32, u32, mpsc::UnboundedReceiver<DataValue>) {
        let (status, subscription, item, rx) = self.monitor_status(name).await;
        assert_eq!(status, StatusCode::Good);
        (subscription, item, rx)
    }

    /// [`monitor`](Self::monitor), with the item's status instead of asserting it is Good.
    async fn monitor_status(
        &self,
        name: &str,
    ) -> (StatusCode, u32, u32, mpsc::UnboundedReceiver<DataValue>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let subscription = self
            .session
            .create_subscription(
                Duration::from_millis(20),
                100,
                10,
                0,
                0,
                true,
                DataChangeCallback::new(move |value, _item| {
                    let _ = tx.send(value);
                }),
            )
            .await
            .unwrap();
        let results = self
            .session
            .create_monitored_items(
                subscription,
                TimestampsToReturn::Both,
                vec![MonitoredItemCreateRequest {
                    item_to_monitor: ReadValueId {
                        node_id: self.id(name),
                        attribute_id: AttributeId::Value as u32,
                        ..Default::default()
                    },
                    monitoring_mode: MonitoringMode::Reporting,
                    requested_parameters: MonitoringParameters {
                        sampling_interval: 0.0,
                        queue_size: 10,
                        discard_oldest: true,
                        // async-opcua reports value changes only without a filter: ask for status changes too
                        filter: ExtensionObject::from_message(DataChangeFilter {
                            trigger: DataChangeTrigger::StatusValue,
                            deadband_type: 0,
                            deadband_value: 0.0,
                        }),
                        ..Default::default()
                    },
                }],
            )
            .await
            .unwrap();
        let r = &results[0].result;
        (r.status_code, subscription, r.monitored_item_id, rx)
    }
}

/// The next data change that satisfies `pred`.
async fn until(
    rx: &mut mpsc::UnboundedReceiver<DataValue>,
    pred: impl Fn(&DataValue) -> bool,
) -> DataValue {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let value = rx.recv().await.unwrap();
            if pred(&value) {
                return value;
            }
        }
    })
    .await
    .unwrap()
}

/// Waits until the PLC's folder shows its tags (built once the PLC connected).
async fn browsable(ua: &Ua) {
    let folder = ua.id("PLC1");
    eventually(async || {
        ua.children(folder.clone())
            .await
            .contains(&"Speed".to_owned())
            .then_some(())
    })
    .await;
}

fn level(value: DataValue) -> u8 {
    match value.value {
        Some(Variant::Byte(b)) => b,
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn browse_the_plc_folder_and_structures() {
    let server = server("security = [\"None\"]\nanonymous = true");
    let ua = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    assert!(
        ua.children(ObjectId::ObjectsFolder.into())
            .await
            .contains(&"PLC1".to_owned())
    );
    browsable(&ua).await;
    let tags = ua.children(ua.id("PLC1")).await;
    for name in [
        "Line1",
        "Arr",
        "Name1",
        "Speed",
        "Count",
        "Program:Station1",
        "Valve1",
    ] {
        assert!(tags.contains(&name.to_owned()), "{name} in {tags:?}");
    }
    assert_eq!(ua.children(ua.id("PLC1/Program:Station1")).await, ["Motor"]);
    assert_eq!(
        ua.children(ua.id("PLC1/Line1")).await,
        ["Bits", "Data", "Motor", "Ready"]
    );
    assert_eq!(
        ua.children(ua.id("PLC1/Line1.Motor")).await,
        ["Count", "Current", "Running", "Speed"]
    );
    // an AOI shows the members readable from outside
    assert_eq!(
        ua.children(ua.id("PLC1/Valve1")).await,
        ["EnableIn", "EnableOut", "Open"]
    );
    assert_eq!(ua.children(ua.id("PLC1/Arr")).await.len(), 5);
    assert!(
        ua.children(ua.id("PLC1/Arr[2]"))
            .await
            .contains(&"Motor".to_owned())
    );
    // types and access
    let data_type = ua.read_attribute("PLC1/Count", AttributeId::DataType).await;
    assert_eq!(
        data_type.value,
        Some(Variant::from(NodeId::from(DataTypeId::Int32)))
    );
    let rank = ua
        .read_attribute("PLC1/Line1.Data", AttributeId::ValueRank)
        .await;
    assert_eq!(rank.value, Some(Variant::Int32(1)));
    // the tag settings make Speed writable; an anonymous session still only reads
    let speed = ua.read_attribute("PLC1/Speed", AttributeId::AccessLevel);
    assert_eq!(level(speed.await), 3);
    let speed = ua.read_attribute("PLC1/Speed", AttributeId::UserAccessLevel);
    assert_eq!(level(speed.await), 1);
    let count = ua.read_attribute("PLC1/Count", AttributeId::AccessLevel);
    assert_eq!(level(count.await), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_poll_only_what_is_read() {
    let server = server("security = [\"None\"]\nanonymous = true");
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    browsable(&ua).await;
    let worker = server.worker("PLC1");
    assert!(worker.tiers().is_empty(), "nothing polled before a read");

    let count = ua.read("PLC1/Count").await;
    assert_eq!(
        (count.value, count.status),
        (Some(Variant::Int32(9)), Some(StatusCode::Good))
    );
    assert!(count.source_timestamp.is_some());
    assert_eq!(worker.tiers().keys().collect::<Vec<_>>(), ["Count"]);

    let speed = ua.read("PLC1/Line1.Motor.Speed").await;
    assert_eq!(speed.value, Some(Variant::Float(1.5)));
    assert_eq!(
        ua.read("PLC1/Name1").await.value,
        Some(Variant::from("hello"))
    );
    let data = ua.read("PLC1/Line1.Data").await;
    let Some(Variant::Array(array)) = data.value else {
        panic!("{data:?}");
    };
    assert_eq!(array.values.len(), 4);
    assert!(array.values.iter().all(|v| matches!(v, Variant::Int32(_))));
    // a structure has no value of its own
    assert_eq!(
        ua.read("PLC1/Line1").await.status,
        Some(StatusCode::BadAttributeIdInvalid)
    );
    assert_eq!(
        ua.read("PLC1/Nope").await.status,
        Some(StatusCode::BadNodeIdUnknown)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_follow_the_tag_settings_and_tokens() {
    let server = server("security = [\"None\"]\nanonymous = true");
    server.connected("PLC1").await;
    let hmi = connect(&server, SecurityPolicy::None, user("hmi1", "s3cret")).await;
    browsable(&hmi).await;
    let access = hmi.read_attribute("PLC1/Speed", AttributeId::UserAccessLevel);
    assert_eq!(level(access.await), 3);
    assert_eq!(hmi.write("PLC1/Speed", 7.25f32).await, StatusCode::Good);
    assert_eq!(server.fake().written(), [("Speed".to_owned(), json!(7.25))]);
    // outside hmi1's write patterns
    assert_eq!(
        hmi.write("PLC1/Count", 3i32).await,
        StatusCode::BadUserAccessDenied
    );
    // inside ops' patterns, but read-only by the tag settings
    let ops = connect(&server, SecurityPolicy::None, user("ops", "ops")).await;
    let access = ops.read_attribute("PLC1/Count", AttributeId::UserAccessLevel);
    assert_eq!(level(access.await), 1);
    assert_eq!(
        ops.write("PLC1/Count", 3i32).await,
        StatusCode::BadNotWritable
    );
    // a token without the write pattern, and an anonymous session
    let viewer = connect(&server, SecurityPolicy::None, user("viewer", "view")).await;
    assert_eq!(
        viewer.write("PLC1/Speed", 1.0f32).await,
        StatusCode::BadUserAccessDenied
    );
    let anonymous = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    assert_eq!(
        anonymous.write("PLC1/Speed", 1.0f32).await,
        StatusCode::BadUserAccessDenied
    );
    assert_eq!(server.fake().written().len(), 1);
    // audited with the token's name
    let lines = audit_lines(&server.audit_log(), 5);
    assert_eq!(
        (&lines[0]["token"], &lines[0]["tag"], &lines[0]["ok"]),
        (&json!("hmi1"), &json!("PLC1/Speed"), &json!(true))
    );
    assert_eq!(lines[1]["kind"], "not_allowed");
    assert_eq!(
        (&lines[2]["token"], &lines[2]["kind"]),
        (&json!("ops"), &json!("not_writable"))
    );
    assert_eq!(lines[3]["token"], "viewer");
    assert_eq!(lines[4]["token"], "anonymous");
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_secrets_and_anonymous_are_refused() {
    let server = server("security = [\"None\"]");
    let addr = server.handle.opcua_addr().unwrap();
    let url = format!("opc.tcp://{addr}/");
    let refused = [
        (user("hmi1", "nope"), StatusCode::BadUserAccessDenied),
        // no anonymous token policy is offered
        (
            IdentityToken::Anonymous,
            StatusCode::BadSecurityPolicyRejected,
        ),
    ];
    for (identity, expected) in refused {
        let mut client = client(&server, false);
        let endpoint = (
            url.as_str(),
            SecurityPolicy::None.to_str(),
            MessageSecurityMode::None,
        );
        let (_session, event_loop) = client
            .connect_to_matching_endpoint(endpoint, identity)
            .await
            .unwrap();
        // without retries the event loop ends with the activation's error
        let status = tokio::time::timeout(Duration::from_secs(10), event_loop.run())
            .await
            .unwrap();
        assert_eq!(status, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn monitored_items_get_changes_and_quality() {
    let server = server("security = [\"None\"]\nanonymous = true");
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    browsable(&ua).await;
    let (subscription, item, mut changes) = ua.monitor("PLC1/Count").await;
    let first = until(&mut changes, |v| v.value.is_some()).await;
    assert_eq!(
        (first.value.clone(), first.status()),
        (Some(Variant::Int32(9)), StatusCode::Good)
    );

    server.fake().set("Count", Value::DInt(10));
    until(&mut changes, |v| v.value == Some(Variant::Int32(10))).await;

    // the connection is lost: the last value, uncertain
    server.fake().fail = true;
    let stale = until(&mut changes, |v| v.status() != StatusCode::Good).await;
    assert_eq!(stale.status(), StatusCode::UncertainLastUsableValue);
    assert_eq!(stale.value, Some(Variant::Int32(10)));
    server.fake().fail = false;
    until(&mut changes, |v| v.status() == StatusCode::Good).await;

    // a disabled item polls nothing; enabled again, it polls again
    let worker = server.worker("PLC1");
    assert!(worker.tiers().contains_key("Count"));
    let items = [item];
    let mode = |mode| ua.session.set_monitoring_mode(subscription, mode, &items);
    assert_eq!(
        mode(MonitoringMode::Disabled).await.unwrap(),
        [StatusCode::Good]
    );
    eventually(async || worker.tiers().is_empty().then_some(())).await;
    assert_eq!(
        mode(MonitoringMode::Reporting).await.unwrap(),
        [StatusCode::Good]
    );
    eventually(async || worker.tiers().contains_key("Count").then_some(())).await;

    // the subscription goes: so does the polling
    ua.session.delete_subscription(subscription).await.unwrap();
    eventually(async || worker.tiers().is_empty().then_some(())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ciplink_clients_see_a_stale_value_as_an_error() {
    // good -> stale (the PLC is lost, the last value is uncertain) -> good, through ciplink's own OPC UA client
    use ciplink::opcua::{OpcUaDriver, OpcUaOptions};
    use ciplink::prelude::*;
    use ciplink::session::SessionOptions;
    let server = server("security = [\"None\"]\nanonymous = true");
    server.connected("PLC1").await;
    let url = format!("opc.tcp://{}/", server.handle.opcua_addr().unwrap());
    let d = tokio::task::spawn_blocking(move || {
        let d = OpcUaDriver::with_session(&url, OpcUaOptions::default(), SessionOptions::off())
            .unwrap();
        assert!(d.open().unwrap());
        d
    })
    .await
    .unwrap();
    let d = Arc::new(d);
    let node = format!("nsu={NAMESPACE_URI};s=PLC1/Count");
    let read = {
        let d = Arc::clone(&d);
        move || {
            let d = Arc::clone(&d);
            let node = node.clone();
            async move {
                tokio::task::spawn_blocking(move || d.read(&[node.as_str()]).unwrap().remove(0))
                    .await
                    .unwrap()
            }
        }
    };
    let good = eventually(async || {
        let r = read().await;
        (r.value.is_some() && r.error.is_none()).then_some(r)
    })
    .await;
    assert_eq!(good.value, Some(Value::DInt(9)));

    server.fake().fail = true;
    let stale = eventually(async || {
        let r = read().await;
        r.error.is_some().then_some(r)
    })
    .await;
    let e = stale.error.as_ref().unwrap();
    assert!(!stale.is_ok());
    assert_eq!(
        stale.value,
        Some(Value::DInt(9)),
        "the last usable value is kept"
    );
    assert_eq!(e.kind, ciplink::ErrorKind::Device);
    assert!(
        e.message.starts_with("UncertainLastUsableValue"),
        "{}",
        e.message
    );
    assert!(e.message.contains("source time"), "{}", e.message);

    server.fake().fail = false;
    server.fake().set("Count", Value::DInt(10));
    let again = eventually(async || {
        let r = read().await;
        (r.error.is_none() && r.value == Some(Value::DInt(10))).then_some(r)
    })
    .await;
    assert!(again.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn monitored_items_past_the_polling_capacity_are_refused() {
    // the polling client holds one subscription of one tag: a second tag cannot be served
    let server = Make {
        server: "grace_s = 0\nmax_subs_per_session = 1\nmax_tags_per_sub = 1\n\n[opcua]\nport = 0\n\
                 security = [\"None\"]\nanonymous = true\n",
        extra: WRITABLE,
        ..Make::default()
    }
    .start(|f| crate::testing::plant(&mut f["PLC1"].lock()));
    server.connected("PLC1").await;
    let one = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    let two = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    browsable(&one).await;
    let (sub_one, _, mut first) = one.monitor("PLC1/Count").await;
    until(&mut first, |v| v.value.is_some()).await;
    // another session, another tag: refused, not Good with no data ever
    let (status, refused, _, _) = two.monitor_status("PLC1/Speed").await;
    assert_eq!(status, StatusCode::BadTooManyMonitoredItems);
    two.session.delete_subscription(refused).await.unwrap();
    // the same tag shares the polling: served
    let (sub_two, _, mut shared) = two.monitor("PLC1/Count").await;
    until(&mut shared, |v| v.value.is_some()).await;
    // once nobody monitors the first tag, the other one is served
    one.session.delete_subscription(sub_one).await.unwrap();
    two.session.delete_subscription(sub_two).await.unwrap();
    let (_, _, mut speed) = two.monitor("PLC1/Speed").await;
    until(&mut speed, |v| v.value.is_some()).await;
    assert_eq!(server.worker("PLC1").tiers().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn encrypted_endpoint_with_a_token() {
    let server = server("trust_client_certs = true");
    server.connected("PLC1").await;
    let ua = connect(
        &server,
        SecurityPolicy::Basic256Sha256,
        user("hmi1", "s3cret"),
    )
    .await;
    browsable(&ua).await;
    assert_eq!(ua.read("PLC1/Count").await.value, Some(Variant::Int32(9)));
    assert_eq!(ua.write("PLC1/Speed", 2.5f32).await, StatusCode::Good);
    assert!(server.dir.path().join("opcua-pki/own/cert.der").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn bit_strings_are_unsigned_integers() {
    // Logix reads a DWORD as 32 BOOLs and a WORD[2] as one list of 32 BOOLs, and writes them so
    let lines = "grace_s = 0\n\n[opcua]\nport = 0\nsecurity = [\"None\"]\n";
    let server = Make {
        server: lines,
        extra: WRITABLE,
        ..Make::default()
    }
    .start(|f| {
        let mut fake = f["PLC1"].lock();
        crate::testing::plant(&mut fake);
        let bits = |word: u32| (0..16).map(move |i| Value::Bool((word >> i) & 1 == 1));
        fake.tags.insert("SpeedMask".into(), atomic("DWORD", &[]));
        fake.tags.insert("SpeedWords".into(), atomic("WORD", &[2]));
        let mask = bits(5).chain(bits(0x8000)).collect();
        fake.set("SpeedMask", Value::Array(mask));
        let words = bits(1).chain(bits(0x8001)).collect();
        fake.set("SpeedWords", Value::Array(words));
    });
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, user("hmi1", "s3cret")).await;
    browsable(&ua).await;
    let mask = ua.read("PLC1/SpeedMask").await;
    assert_eq!(mask.value, Some(Variant::UInt32(0x8000_0005)));
    let words = ua.read("PLC1/SpeedWords").await;
    let Some(Variant::Array(words)) = words.value else {
        panic!("{words:?}");
    };
    assert_eq!(words.values, [Variant::UInt16(1), Variant::UInt16(0x8001)]);

    let bools = |word: u64, n: u32| json!((0..n).map(|i| (word >> i) & 1 == 1).collect::<Vec<_>>());
    assert_eq!(ua.write("PLC1/SpeedMask", 6u32).await, StatusCode::Good);
    assert_eq!(
        ua.write_range("PLC1/SpeedWords", NumericRange::Index(1), 3u16)
            .await,
        StatusCode::Good
    );
    assert_eq!(
        server.fake().written(),
        [
            ("SpeedMask".to_owned(), bools(6, 32)),
            ("SpeedWords[1]".to_owned(), bools(3, 16)),
        ]
    );
    // a negative value is no bit string
    assert_eq!(
        ua.write("PLC1/SpeedMask", -1i32).await,
        StatusCode::BadTypeMismatch
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn s7_bit_strings_are_plain_integers() {
    // classic S7 reads and writes a WORD, a WORD[2] and a DWORD[2] as integers, not as lists of BOOLs
    let lines = "grace_s = 0\n\n[opcua]\nport = 0\nsecurity = [\"None\"]\n";
    let extra = format!("protocol = \"s7\"\n{WRITABLE}");
    let server = Make {
        server: lines,
        extra: &extra,
        ..Make::default()
    }
    .start(|f| {
        let mut fake = f["PLC1"].lock();
        crate::testing::plant(&mut fake);
        let s7 = |t: &str, dims: &[u64]| Node {
            bool_words: false,
            ..atomic(t, dims)
        };
        fake.tags.insert("SpeedWord".into(), s7("WORD", &[]));
        fake.tags.insert("SpeedWords".into(), s7("WORD", &[2]));
        fake.tags.insert("SpeedLongs".into(), s7("DWORD", &[2]));
        fake.set("SpeedWord", Value::UInt(5));
        let words = vec![Value::UInt(1), Value::UInt(0x8001)];
        fake.set("SpeedWords", Value::Array(words));
        let longs = vec![Value::UDInt(7), Value::UDInt(8)];
        fake.set("SpeedLongs", Value::Array(longs));
    });
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, user("hmi1", "s3cret")).await;
    browsable(&ua).await;
    assert_eq!(
        ua.read("PLC1/SpeedWord").await.value,
        Some(Variant::UInt16(5))
    );
    let Some(Variant::Array(words)) = ua.read("PLC1/SpeedWords").await.value else {
        panic!("SpeedWords");
    };
    assert_eq!(words.values, [Variant::UInt16(1), Variant::UInt16(0x8001)]);
    let Some(Variant::Array(longs)) = ua.read("PLC1/SpeedLongs").await.value else {
        panic!("SpeedLongs");
    };
    assert_eq!(longs.values, [Variant::UInt32(7), Variant::UInt32(8)]);

    assert_eq!(ua.write("PLC1/SpeedWord", 6u16).await, StatusCode::Good);
    assert_eq!(
        server.fake().written(),
        [("SpeedWord".to_owned(), json!(6))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_indexed_write_selects_the_plc_element_s7plus() {
    // ARRAY[1..3]: OPC UA index 1 (zero-based) is PLC element 2
    use ciplink_sim::s7plus::S7PlusSimulator;
    let sim = S7PlusSimulator::from_json(
        r#"{"s7plus": {"dbs": [{"name": "SpeedLine", "number": 5, "members": {
            "Items": "ARRAY[1..3] OF INT"}}]}}"#,
    )
    .unwrap();
    sim.set_value("SpeedLine.Items", &json!([10, 20, 30]))
        .unwrap();
    let plc = sim.serve("127.0.0.1:0").unwrap();
    let path = format!("127.0.0.1:{}", plc.port());
    let server = Make {
        server: "grace_s = 0\n\n[opcua]\nport = 0\nsecurity = [\"None\"]\n",
        extra: &format!("protocol = \"s7plus\"\n{WRITABLE}"),
        real: Some(&path),
        ..Make::default()
    }
    .start(|_| {});
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, user("hmi1", "s3cret")).await;
    let items = "PLC1/SpeedLine.Items";
    eventually(async || ua.read(items).await.value.map(|_| ())).await;
    assert_eq!(
        ua.write_range(items, NumericRange::Index(1), 77i16).await,
        StatusCode::Good
    );
    assert_eq!(sim.value("SpeedLine.Items").unwrap(), json!([10, 77, 30]));
    assert_eq!(
        ua.write_range(items, NumericRange::Index(3), 1i16).await,
        StatusCode::BadIndexRangeNoData
    );
    assert_eq!(sim.value("SpeedLine.Items").unwrap(), json!([10, 77, 30]));
}

/// The values of an array variable as i16s, and its dimensions.
fn int16s(value: &DataValue) -> (Vec<i16>, Option<Vec<u32>>) {
    let Some(Variant::Array(a)) = &value.value else {
        panic!("{value:?}");
    };
    let values = a
        .values
        .iter()
        .map(|v| match v {
            Variant::Int16(i) => *i,
            other => panic!("{other:?}"),
        })
        .collect();
    (values, a.dimensions.clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn element_writes_of_multi_dimensional_arrays_read_back_at_once() {
    // ARRAY[1..2, 0..2]: OPC UA index "1,2" is PLC element [2,2]; a Read straight after an element write (the next
    // poll is 2 s away) already has the new array
    use ciplink_sim::s7plus::S7PlusSimulator;
    let sim = S7PlusSimulator::from_json(
        r#"{"s7plus": {"dbs": [{"name": "SpeedLine", "number": 5, "members": {
            "Items": "ARRAY[1..3] OF INT", "Grid": "ARRAY[1..2, 0..2] OF INT"}}]}}"#,
    )
    .unwrap();
    sim.set_value("SpeedLine.Items", &json!([10, 20, 30]))
        .unwrap();
    let plc = sim.serve("127.0.0.1:0").unwrap();
    let path = format!("127.0.0.1:{}", plc.port());
    let server = Make {
        server: "grace_s = 0\n\n[opcua]\nport = 0\nsecurity = [\"None\"]\n",
        extra: &format!("protocol = \"s7plus\"\n{WRITABLE}{SLOW}"),
        real: Some(&path),
        ..Make::default()
    }
    .start(|_| {});
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, user("hmi1", "s3cret")).await;
    let (items, grid) = ("PLC1/SpeedLine.Items", "PLC1/SpeedLine.Grid");
    eventually(async || ua.read(items).await.value.map(|_| ())).await;
    eventually(async || ua.read(grid).await.value.map(|_| ())).await;

    assert_eq!(
        ua.write_range(items, NumericRange::Index(2), 99i16).await,
        StatusCode::Good
    );
    assert_eq!(int16s(&ua.read(items).await).0, [10, 20, 99]);

    let at =
        |i, j| NumericRange::MultipleRanges(vec![NumericRange::Index(i), NumericRange::Index(j)]);
    assert_eq!(ua.write_range(grid, at(1, 2), 7i16).await, StatusCode::Good);
    assert_eq!(sim.value("SpeedLine.Grid[2,2]").unwrap(), json!(7));
    assert_eq!(sim.value("SpeedLine.Grid[1,2]").unwrap(), json!(0));
    let (values, dims) = int16s(&ua.read(grid).await);
    assert_eq!((values, dims), (vec![0, 0, 0, 0, 0, 7], Some(vec![2, 3])));
    // past the end, one index for two dimensions, a range of elements
    assert_eq!(
        ua.write_range(grid, at(2, 0), 1i16).await,
        StatusCode::BadIndexRangeNoData
    );
    assert_eq!(
        ua.write_range(grid, NumericRange::Index(1), 1i16).await,
        StatusCode::BadIndexRangeInvalid
    );
    let rows =
        NumericRange::MultipleRanges(vec![NumericRange::Range(0, 1), NumericRange::Index(0)]);
    assert_eq!(
        ua.write_range(grid, rows, 1i16).await,
        StatusCode::BadWriteNotSupported
    );
    // a whole elementary array is written as the driver writes it, a multi-dimensional one in row-major order
    assert_eq!(ua.write(items, vec![1i16, 2, 3]).await, StatusCode::Good);
    assert_eq!(sim.value("SpeedLine.Items").unwrap(), json!([1, 2, 3]));
    assert_eq!(int16s(&ua.read(items).await).0, [1, 2, 3]);
    assert_eq!(
        ua.write(grid, vec![1i16, 2, 3, 4, 5, 6]).await,
        StatusCode::Good
    );
    assert_eq!(sim.value("SpeedLine.Grid[2,0]").unwrap(), json!(4));
    assert_eq!(sim.value("SpeedLine.Grid[1,2]").unwrap(), json!(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scalar_reads_back_at_once() {
    // the next poll is 2 s away: the Read straight after the write gets the value the write read back
    let server = Make {
        server: "grace_s = 0\n\n[opcua]\nport = 0\nsecurity = [\"None\"]\n",
        extra: &format!("{WRITABLE}{SLOW}"),
        ..Make::default()
    }
    .start(|f| crate::testing::plant(&mut f["PLC1"].lock()));
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, user("hmi1", "s3cret")).await;
    browsable(&ua).await;
    eventually(async || ua.read("PLC1/Speed").await.value.map(|_| ())).await;
    for speed in [3.5f32, 4.5, 5.5] {
        assert_eq!(ua.write("PLC1/Speed", speed).await, StatusCode::Good);
        assert_eq!(
            ua.read("PLC1/Speed").await.value,
            Some(Variant::Float(speed))
        );
    }
}

/// A server whose polling holds one subscription of `tags` tags.
fn small(tags: usize, subs: usize) -> TestServer {
    Make {
        server: &format!(
            "grace_s = 0\nmax_subs_per_session = {subs}\nmax_tags_per_sub = {tags}\n\n[opcua]\nport = 0\n\
             security = [\"None\"]\nanonymous = true\n"
        ),
        extra: WRITABLE,
        ..Make::default()
    }
    .start(|f| crate::testing::plant(&mut f["PLC1"].lock()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_past_the_polling_capacity_answers_at_once() {
    let server = small(1, 1);
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    browsable(&ua).await;
    let (_, _, mut count) = ua.monitor("PLC1/Count").await;
    until(&mut count, |v| v.value.is_some()).await;
    let start = Instant::now();
    let speed = ua.read("PLC1/Speed").await;
    assert_eq!(speed.status, Some(StatusCode::BadResourceUnavailable));
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    // the polled tag still reads
    assert_eq!(ua.read("PLC1/Count").await.value, Some(Variant::Int32(9)));
}

#[tokio::test(flavor = "multi_thread")]
async fn items_past_max_tags_per_sub_get_their_own_status() {
    // room for two tags in all, one per subscription: of two items in one request, the second is refused alone
    let server = small(1, 2);
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    browsable(&ua).await;
    let subscription = ua
        .session
        .create_subscription(
            Duration::from_millis(20),
            100,
            10,
            0,
            0,
            true,
            DataChangeCallback::new(|_, _| {}),
        )
        .await
        .unwrap();
    let item = |name: &str| MonitoredItemCreateRequest {
        item_to_monitor: ReadValueId {
            node_id: ua.id(name),
            attribute_id: AttributeId::Value as u32,
            ..Default::default()
        },
        monitoring_mode: MonitoringMode::Reporting,
        requested_parameters: MonitoringParameters {
            sampling_interval: 0.0,
            queue_size: 1,
            discard_oldest: true,
            ..Default::default()
        },
    };
    let create = |names: &[&str]| {
        ua.session.create_monitored_items(
            subscription,
            TimestampsToReturn::Both,
            names.iter().map(|n| item(n)).collect(),
        )
    };
    let results = create(&["PLC1/Count", "PLC1/Speed"]).await.unwrap();
    let statuses: Vec<StatusCode> = results.iter().map(|r| r.result.status_code).collect();
    assert_eq!(
        statuses,
        [StatusCode::Good, StatusCode::BadTooManyMonitoredItems]
    );
    // the subscription is full until its item goes
    let again = create(&["PLC1/Speed"]).await.unwrap();
    assert_eq!(
        again[0].result.status_code,
        StatusCode::BadTooManyMonitoredItems
    );
    let id = results[0].result.monitored_item_id;
    ua.session
        .delete_monitored_items(subscription, &[id])
        .await
        .unwrap();
    let after = create(&["PLC1/Speed"]).await.unwrap();
    assert_eq!(after[0].result.status_code, StatusCode::Good);
}

#[test]
fn subscriptions_keep_their_intervals() {
    // a client's keep-alive interval may be longer than async-opcua's 30 s default: its PublishRequests (timeout
    // hint 0, "no timeout") must wait for the keep-alive, not end in BadTimeout; a 100 ms publishing interval is
    // served within 10 ms (asyncua checked live: keep-alives every 45 s, not 68 s); max_tags_per_sub is ours
    let text = "[opcua]\nport = 0\n";
    let config =
        crate::config::parse_config(&toml::from_str(text).unwrap(), std::path::Path::new("base"))
            .unwrap();
    let builder = settings(config.opcua.as_ref().unwrap(), 10, 0);
    let config = builder.config();
    assert_eq!(
        config.publish_timeout_default_ms,
        PUBLISH_TIMEOUT.as_millis() as u64
    );
    assert!(PUBLISH_TIMEOUT >= Duration::from_secs(3600));
    assert_eq!(config.subscription_poll_interval_ms, 10);
    assert_eq!(config.limits.subscriptions.max_monitored_items_per_sub, 0);
}

#[test]
fn writes_and_their_read_back() {
    let var = |dims: Option<Vec<u32>>, lower: Vec<i64>, bits| TagVar {
        name: "P/A".into(),
        scalar: Scalar::Int16,
        dims,
        bits,
        lower,
    };
    let at = |v: &TagVar, range: NumericRange, value: Variant| prepare(v, &range, Some(&value));
    let grid = var(Some(vec![2, 3]), vec![1, 0], 0);
    let range = NumericRange::MultipleRanges(vec![NumericRange::Index(1), NumericRange::Index(2)]);
    let write = at(&grid, range, Variant::Int16(7)).unwrap();
    assert_eq!(
        (write.name.as_str(), write.value, write.element),
        ("P/A[2,2]", json!(7), Some(5))
    );
    let items = var(Some(vec![3]), vec![1], 0);
    let write = at(&items, NumericRange::Index(0), Variant::Int16(4)).unwrap();
    assert_eq!((write.name.as_str(), write.element), ("P/A[1]", Some(0)));
    let whole = at(&items, NumericRange::None, Variant::from(vec![1i16, 2, 3])).unwrap();
    assert_eq!((whole.value, whole.element), (json!([1, 2, 3]), None));
    assert_eq!(
        at(&items, NumericRange::Index(3), Variant::Int16(1)),
        Err(StatusCode::BadIndexRangeNoData)
    );
    assert_eq!(
        at(
            &var(None, vec![], 0),
            NumericRange::Index(0),
            Variant::Int16(1)
        ),
        Err(StatusCode::BadWriteNotSupported)
    );

    // the read-back into the latest entry of the array: nested lists come back flat
    let entry = |value, quality| Entry {
        value,
        quality,
        t: 0,
        error: None,
    };
    let latest = entry(json!([[1, 2, 3], [4, 5, 6]]), Quality::Good);
    let patched = written_entry(Some(&latest), &grid, Some(5), json!(7)).unwrap();
    assert_eq!(
        (patched.value, patched.quality),
        (json!([1, 2, 3, 4, 5, 7]), Quality::Good)
    );
    // no good array to patch: left to the next poll
    assert_eq!(written_entry(None, &grid, Some(5), json!(7)), None);
    let stale = entry(json!([1, 2, 3, 4, 5, 6]), Quality::Stale);
    assert_eq!(written_entry(Some(&stale), &grid, Some(5), json!(7)), None);
    assert_eq!(written_entry(Some(&latest), &grid, Some(6), json!(7)), None);
    // a scalar takes the value read back
    let scalar = written_entry(None, &var(None, vec![], 0), None, json!(3)).unwrap();
    assert_eq!(scalar.value, json!(3));
    // a Logix WORD[2]: one flat list of BOOLs, the element is 16 of them
    let words = TagVar {
        scalar: Scalar::UInt16,
        ..var(Some(vec![2]), vec![], 16)
    };
    let bools = |w: u16| json!((0..16).map(|i| (w >> i) & 1 == 1).collect::<Vec<_>>());
    let flat: Vec<Json> = [bools(1), bools(2)]
        .iter()
        .flat_map(|b| b.as_array().unwrap().clone())
        .collect();
    let latest = entry(Json::Array(flat), Quality::Good);
    let patched = written_entry(Some(&latest), &words, Some(1), bools(5)).unwrap();
    let Some(Variant::Array(a)) = variant(&patched.value, &words) else {
        panic!("{patched:?}");
    };
    assert_eq!(a.values, [Variant::UInt16(1), Variant::UInt16(5)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_indexed_write_selects_the_element_of_an_s7_alias() {
    // a configured array alias: OPC UA index 1 is the alias's second INT, DB1.DBW2
    use ciplink_sim::s7::{S7Area, S7Simulator};
    let sim = S7Simulator::from_json(r#"{"s7": {"dbs": [{"number": 1, "size": 16}]}}"#).unwrap();
    sim.set_bytes(S7Area::Db(1), 0, &[0, 10, 0, 20, 0, 30])
        .unwrap();
    let plc = sim.serve("127.0.0.1:0").unwrap();
    let path = format!("127.0.0.1:{}", plc.port());
    let server = Make {
        server: "grace_s = 0\n\n[opcua]\nport = 0\nsecurity = [\"None\"]\n",
        extra: &format!(
            "protocol = \"s7\"\n{WRITABLE}[plc.PLC1.s7.tags]\nSpeedItems = \"DB1.DBW0:INT{{3}}\"\n"
        ),
        real: Some(&path),
        ..Make::default()
    }
    .start(|_| {});
    server.connected("PLC1").await;
    let ua = connect(&server, SecurityPolicy::None, user("hmi1", "s3cret")).await;
    let items = "PLC1/SpeedItems";
    eventually(async || ua.read(items).await.value.map(|_| ())).await;
    assert_eq!(
        ua.write_range(items, NumericRange::Index(1), 77i16).await,
        StatusCode::Good
    );
    assert_eq!(
        sim.bytes(S7Area::Db(1), 0, 6).unwrap(),
        [0, 10, 0, 77, 0, 30]
    );
    assert_eq!(
        ua.write_range(items, NumericRange::Index(3), 1i16).await,
        StatusCode::BadIndexRangeNoData
    );
    assert_eq!(
        sim.bytes(S7Area::Db(1), 0, 6).unwrap(),
        [0, 10, 0, 77, 0, 30]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tokens_named_anonymous_are_not_anonymous_sessions() {
    let server = server(
        "security = [\"None\"]\nanonymous = true\n\n\
         [token.anonymous]\nsecret = \"a\"\nwrite = [\"PLC1/*\"]\n\n\
         [token.ANONYMOUS]\nsecret = \"b\"\nwrite = [\"PLC1/*\"]",
    );
    server.connected("PLC1").await;
    // the tokens write first: their clients must not serve the anonymous session after them
    for (name, secret) in [("anonymous", "a"), ("ANONYMOUS", "b")] {
        let ua = connect(&server, SecurityPolicy::None, user(name, secret)).await;
        browsable(&ua).await;
        let access = ua.read_attribute("PLC1/Speed", AttributeId::UserAccessLevel);
        assert_eq!(level(access.await), 3, "{name}");
        assert_eq!(ua.write("PLC1/Speed", 1.0f32).await, StatusCode::Good);
    }
    let anonymous = connect(&server, SecurityPolicy::None, IdentityToken::Anonymous).await;
    assert_eq!(
        anonymous.write("PLC1/Speed", 2.0f32).await,
        StatusCode::BadUserAccessDenied
    );
    assert_eq!(server.fake().written().len(), 2);
}

#[test]
fn a_bad_certificate_stops_the_start() {
    let dir = TempDir::new();
    let own = dir.path().join("opcua-pki").join("own");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("cert.der"), "not a certificate").unwrap();
    let path = dir.path().join("tagserver.toml");
    std::fs::write(
        &path,
        "[server]\nport = 0\naudit_log = \"\"\npages_file = \"\"\n\n[opcua]\nport = 0\n",
    )
    .unwrap();
    let config = crate::config::load_config(&path).unwrap();
    let err = crate::server::ServerHandle::start(config, crate::factory(false))
        .err()
        .unwrap();
    assert!(err.contains("OPC UA certificate"), "{err}");
}

// ------------------------------------------------------------------------------------------------ mapping

#[test]
fn values_as_variants() {
    let var = |scalar, dims: Option<Vec<u32>>| TagVar {
        name: "P/T".into(),
        scalar,
        dims,
        bits: 0,
        lower: Vec::new(),
    };
    assert_eq!(
        variant(&json!(5), &var(Scalar::Int16, None)),
        Some(Variant::Int16(5))
    );
    assert_eq!(variant(&json!(70000), &var(Scalar::Int16, None)), None);
    let nan = variant(&json!("NaN"), &var(Scalar::Double, None));
    assert!(matches!(nan, Some(Variant::Double(d)) if d.is_nan()));
    assert_eq!(
        variant(&json!([true, false, true]), &var(Scalar::UInt32, None)),
        Some(Variant::UInt32(5))
    );
    assert_eq!(
        variant(&json!(true), &var(Scalar::Any, None)),
        Some(Variant::Boolean(true))
    );
    let matrix = variant(
        &json!([[1, 2], [3, 4]]),
        &var(Scalar::Int32, Some(vec![2, 2])),
    );
    let Some(Variant::Array(a)) = matrix else {
        panic!("{matrix:?}");
    };
    assert_eq!((a.values.len(), a.dimensions), (4, Some(vec![2, 2])));
    // a Logix WORD[2]: one flat list of BOOLs, a word per 16
    let words = TagVar {
        bits: 16,
        lower: Vec::new(),
        ..var(Scalar::UInt16, Some(vec![2]))
    };
    let mut flat = vec![json!(false); 32];
    flat[0] = json!(true);
    flat[17] = json!(true);
    let Some(Variant::Array(a)) = variant(&json!(flat), &words) else {
        panic!("WORD[2]");
    };
    assert_eq!(a.values, [Variant::UInt16(1), Variant::UInt16(2)]);
    assert_eq!(variant(&json!(vec![true; 15]), &words), None);
    assert_eq!(bit_list(&json!(256), 8), None);
    assert_eq!(
        bit_list(&json!([1, 2]), 2),
        Some(json!([true, false, false, true]))
    );
    // a value that does not fit is no good value
    let entry = Entry {
        value: json!(70000),
        quality: Quality::Good,
        t: 0,
        error: None,
    };
    let value = data_value(&entry, &var(Scalar::Int16, None));
    assert_eq!(
        (value.value, value.status),
        (None, Some(StatusCode::BadTypeMismatch))
    );
    assert_eq!(json_of(&Variant::Float(1.5)), Some(json!(1.5)));
    assert_eq!(json_of(&Variant::Double(f64::NAN)), None);
    assert_eq!(Scalar::of("UDT_X"), Scalar::Any);
}

#[test]
fn qualities_as_status_codes() {
    use crate::values::ReadError;
    let entry = |value, quality, kind: Option<ciplink::ErrorKind>| Entry {
        value,
        quality,
        t: 0,
        error: kind.map(|kind| ReadError {
            kind,
            message: String::new(),
        }),
    };
    let status = |value, quality, kind| status_of(&entry(value, quality, kind));
    assert_eq!(status(json!(1), Quality::Good, None), StatusCode::Good);
    assert_eq!(
        status(json!(1), Quality::Stale, None),
        StatusCode::UncertainLastUsableValue
    );
    assert_eq!(
        status(json!(null), Quality::Stale, None),
        StatusCode::BadNotConnected
    );
    assert_eq!(
        status(
            json!(null),
            Quality::Missing,
            Some(ciplink::ErrorKind::NotFound)
        ),
        StatusCode::BadNotFound
    );
    assert_eq!(
        status(json!(1), Quality::Bad, Some(ciplink::ErrorKind::Comm)),
        StatusCode::BadCommunicationError
    );
    let failed = |kind| write_status(&WriteResult::failed("x", kind));
    assert_eq!(
        failed(crate::kinds::WriteErrorKind::NotAllowed),
        StatusCode::BadUserAccessDenied
    );
    assert_eq!(
        failed(crate::kinds::WriteErrorKind::OutOfRange),
        StatusCode::BadOutOfRange
    );
}
