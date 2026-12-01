#![allow(clippy::unwrap_used)]

use super::*;
use crate::session::*;
use ciplink_sim::opcua::{OpcUaSim, OpcUaSimConfig};
use serde_json::json;
use std::sync::Condvar;
use std::time::Instant;

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn take(p: *mut c_char) -> String {
    assert!(!p.is_null());
    // SAFETY: a live string from the library, freed right after copying.
    let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned();
    // SAFETY: as above.
    unsafe { ciplink_string_free(p) };
    s
}

fn thread_error() -> String {
    // SAFETY: NULL asks for the calling thread's error.
    take(unsafe { ciplink_last_error(ptr::null()) })
}

fn serve() -> OpcUaSim {
    let path = format!(
        "{}/../../tools/sim/example_opcua.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let config = OpcUaSimConfig::from_json(&std::fs::read_to_string(path).unwrap()).unwrap();
    OpcUaSim::serve(&config, "127.0.0.1:0").unwrap()
}

struct Handle(*mut CiplinkDriver);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: made by a `_new` in this test, freed once.
        unsafe { ciplink_driver_free(self.0) };
    }
}

impl Handle {
    fn new(url: &str, options: &str) -> Result<Handle, (CiplinkStatus, String)> {
        let url = cstr(url);
        let options = cstr(options);
        let mut h = ptr::null_mut();
        // SAFETY: valid pointers for the call.
        let st = unsafe { ciplink_opcua_new(url.as_ptr(), options.as_ptr(), &mut h) };
        if st == CiplinkStatus::Ok {
            Ok(Handle(h))
        } else {
            assert!(h.is_null());
            Err((st, thread_error()))
        }
    }

    fn json(&self, f: impl FnOnce(*mut *mut c_char) -> CiplinkStatus) -> Json {
        let mut out = ptr::null_mut();
        let st = f(&mut out);
        assert_eq!(st, CiplinkStatus::Ok, "{}", thread_error());
        serde_json::from_str(&take(out)).unwrap()
    }

    fn read(&self, tags: &[&str]) -> Json {
        let names: Vec<CString> = tags.iter().map(|t| cstr(t)).collect();
        let ptrs: Vec<*const c_char> = names.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: valid pointers for the call.
        self.json(|o| unsafe { ciplink_read(self.0, ptrs.as_ptr(), ptrs.len(), o) })
    }
}

fn open(sim: &OpcUaSim, options: &str) -> Handle {
    let h = Handle::new(&sim.url(), options).unwrap();
    // SAFETY: a live handle.
    assert_eq!(
        unsafe { ciplink_open(h.0) },
        CiplinkStatus::Ok,
        "{}",
        thread_error()
    );
    h
}

#[test]
fn options_are_checked() {
    let (st, msg) = Handle::new("192.0.2.1:4840", "{}").err().unwrap();
    assert_eq!(st, CiplinkStatus::Request, "{msg}");
    let (st, msg) = Handle::new("opc.tcp://192.0.2.1", r#"{"security_mode": "Loud"}"#)
        .err()
        .unwrap();
    assert_eq!(st, CiplinkStatus::InvalidArgument, "{msg}");
    let (st, _) = Handle::new("opc.tcp://192.0.2.1", r#"{"timeout": "soon"}"#)
        .err()
        .unwrap();
    assert_eq!(st, CiplinkStatus::InvalidArgument);
    assert!(Handle::new("opc.tcp://192.0.2.1", r#"{"reconnect": false}"#).is_ok());
}

#[test]
fn read_write_and_browse() {
    let sim = serve();
    let h = open(
        &sim,
        r#"{"username": "operator", "password": "secret", "timeout": 5, "reconnect": false}"#,
    );
    // SAFETY: a live handle.
    assert!(unsafe { ciplink_connected(h.0) });
    let speed = sim.node_id("Line1.Speed");
    let r = h.read(&[&speed, "ns=2;s=No.Such"]);
    assert_eq!(r[0]["value"], json!(1.5));
    assert_eq!(r[0]["type"], json!("Double"));
    assert_eq!(r[1]["error"]["kind"], json!("not_found"));

    let items = cstr(&json!([[speed, 4], [sim.node_id("Line1.Recipe"), [7, 8, 9]]]).to_string());
    // SAFETY: valid pointers for the call.
    let w = h.json(|o| unsafe { ciplink_write(h.0, items.as_ptr(), o) });
    assert_eq!(w[0]["error"], Json::Null, "{w}");
    assert_eq!(w[1]["type"], json!("Int16[3]"));
    assert_eq!(sim.value("Line1.Speed"), Ok(json!(4.0)));
    assert_eq!(sim.value("Line1.Recipe"), Ok(json!([7, 8, 9])));

    let node = cstr(&sim.node_id("Line1"));
    // SAFETY: valid pointers for the call.
    let children = h.json(|o| unsafe { ciplink_opcua_browse(h.0, node.as_ptr(), o) });
    let speed_node = children
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["browse_name"] == json!("Speed"))
        .cloned()
        .unwrap();
    assert_eq!(speed_node["node_id"], json!(speed));
    assert_eq!(speed_node["node_class"], json!("Variable"));
    assert_eq!(speed_node["data_type"], json!("Double"));

    // CIP-only calls
    let mut size = 0u16;
    // SAFETY: valid pointers for the call.
    assert_eq!(
        unsafe { ciplink_connection_size(h.0, &mut size) },
        CiplinkStatus::Unsupported
    );
}

#[test]
fn subscriptions_report_changes() {
    let sim = serve();
    let h = open(&sim, r#"{"reconnect": false}"#);

    #[derive(Default)]
    struct Seen {
        values: Mutex<Vec<Json>>,
        cv: Condvar,
    }
    unsafe extern "C" fn on_changes(user: *mut c_void, json: *const c_char) {
        // SAFETY: `user` is the test's Seen and `json` a valid string during the call.
        let (seen, text) = unsafe { (&*(user as *const Seen), CStr::from_ptr(json)) };
        let results: Json = serde_json::from_str(text.to_str().unwrap()).unwrap();
        for r in results.as_array().unwrap() {
            seen.values.lock().unwrap().push(r["value"].clone());
        }
        seen.cv.notify_all();
    }
    let seen = Seen::default();
    let count = cstr(&sim.node_id("Line1.Count"));
    let tags = [count.as_ptr()];
    let options = cstr(r#"{"interval": 0.05}"#);
    let mut sub = ptr::null_mut();
    // SAFETY: valid pointers; `seen` outlives the subscription (freed below).
    let st = unsafe {
        ciplink_subscribe(
            h.0,
            tags.as_ptr(),
            1,
            options.as_ptr(),
            Some(on_changes),
            &seen as *const Seen as *mut c_void,
            &mut sub,
        )
    };
    assert_eq!(st, CiplinkStatus::Ok, "{}", thread_error());
    let wait_for = |value: Json| {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut values = seen.values.lock().unwrap();
        while !values.contains(&value) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "no {value} in {values:?}");
            values = seen.cv.wait_timeout(values, left).unwrap().0;
        }
    };
    wait_for(json!(-300));
    sim.set("Line1.Count", &json!(12)).unwrap();
    wait_for(json!(12));
    // SAFETY: made above, freed once.
    unsafe { ciplink_subscription_free(sub) };
}
