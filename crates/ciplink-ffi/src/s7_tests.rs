#![allow(clippy::unwrap_used)]

use super::*;
use crate::session::*;
use ciplink_sim::s7::{S7Area, S7Fault, S7Server, S7Simulator};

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

fn serve() -> (S7Simulator, S7Server) {
    let path = format!(
        "{}/../../tools/sim/example_s7.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let sim = S7Simulator::from_file(path).unwrap();
    let server = sim.serve("127.0.0.1:0").unwrap();
    (sim, server)
}

struct Handle(*mut CiplinkDriver);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: made by `ciplink_s7_new` in this test, freed once.
        unsafe { ciplink_driver_free(self.0) };
    }
}

impl Handle {
    fn new(server: &S7Server, options: &str) -> Result<Handle, (CiplinkStatus, String)> {
        let path = cstr(&format!("127.0.0.1:{}", server.port()));
        let options = cstr(options);
        let mut h = ptr::null_mut();
        // SAFETY: valid pointers for the call.
        let st = unsafe { ciplink_s7_new(path.as_ptr(), options.as_ptr(), &mut h) };
        if st == CiplinkStatus::Ok {
            Ok(Handle(h))
        } else {
            assert!(h.is_null());
            Err((st, thread_error()))
        }
    }

    fn open(&self) -> CiplinkStatus {
        // SAFETY: a live handle.
        unsafe { ciplink_open(self.0) }
    }

    fn json(&self, f: impl FnOnce(*mut *mut c_char) -> CiplinkStatus) -> Json {
        let mut out = ptr::null_mut();
        let st = f(&mut out);
        assert_eq!(st, CiplinkStatus::Ok, "{}", thread_error());
        serde_json::from_str(&take(out)).unwrap()
    }

    fn status(&self, f: impl FnOnce(*mut *mut c_char) -> CiplinkStatus) -> CiplinkStatus {
        let mut out = ptr::null_mut();
        let st = f(&mut out);
        assert!(out.is_null());
        st
    }

    fn read(&self, tags: &[&str]) -> Json {
        let names: Vec<CString> = tags.iter().map(|t| cstr(t)).collect();
        let ptrs: Vec<*const c_char> = names.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: valid pointers for the call.
        self.json(|o| unsafe { ciplink_read(self.0, ptrs.as_ptr(), ptrs.len(), o) })
    }

    fn write(&self, items: &str) -> Json {
        let items = cstr(items);
        // SAFETY: valid pointers for the call.
        self.json(|o| unsafe { ciplink_write(self.0, items.as_ptr(), o) })
    }
}

#[test]
fn options_are_checked() {
    let (_sim, server) = serve();
    let (st, msg) = Handle::new(&server, r#"{"slot": 40}"#).err().unwrap();
    assert_eq!(st, CiplinkStatus::Request, "{msg}");
    let (st, _) = Handle::new(&server, r#"{"rack": "one"}"#).err().unwrap();
    assert_eq!(st, CiplinkStatus::InvalidArgument);
    let (st, msg) = Handle::new(&server, r#"{"pdu_size": 0}"#).err().unwrap();
    assert_eq!(st, CiplinkStatus::InvalidArgument);
    assert!(msg.contains("pdu_size"), "{msg}");
    let h = Handle::new(&server, r#"{"socket_timeout": 2.5, "slot": 2}"#).unwrap();
    let mut t = 0.0;
    let mut pdu = 7u16;
    // SAFETY: a live handle and writable outputs.
    unsafe {
        assert_eq!(ciplink_socket_timeout(h.0, &mut t), CiplinkStatus::Ok);
        assert_eq!(ciplink_s7_pdu_size(h.0, &mut pdu), CiplinkStatus::Ok);
        assert!(!ciplink_connected(h.0));
        assert_eq!(
            ciplink_set_socket_timeout(h.0, -1.0),
            CiplinkStatus::InvalidArgument
        );
    }
    assert_eq!((t, pdu), (2.5, 0));
}

#[test]
fn reads_writes_and_cpu_info_through_the_generic_calls() {
    let (sim, server) = serve();
    let h = Handle::new(&server, r#"{"keep_alive": null, "reconnect": false}"#).unwrap();
    assert_eq!(h.open(), CiplinkStatus::Ok, "{}", thread_error());
    let mut pdu = 0u16;
    // SAFETY: a live handle and a writable u16.
    assert_eq!(
        unsafe { ciplink_s7_pdu_size(h.0, &mut pdu) },
        CiplinkStatus::Ok
    );
    assert_eq!(pdu, 480);

    let r = h.read(&[
        "DB1.DBD0:REAL",
        "MW10",
        "DB1.DBB6:STRING[10]",
        "DB9.DBW0",
        "I0.1",
    ]);
    assert_eq!(r[0]["value"], 1.5);
    assert_eq!(r[0]["type"], "REAL");
    assert_eq!(r[1]["value"], 7);
    assert_eq!(r[1]["type"], "WORD");
    assert_eq!(r[2]["value"], "abc");
    assert_eq!(r[3]["error"]["kind"], "not_found");
    assert_eq!(r[4]["value"], true);

    let w = h.write(r#"[["DB1.DBW2:INT", -5], ["M0.0", true], ["MW12", "x"]]"#);
    assert_eq!(w[0]["error"], Json::Null);
    assert_eq!(w[1]["error"], Json::Null);
    assert_eq!(w[2]["error"]["kind"], "bad_value");
    assert_eq!(sim.bytes(S7Area::Db(1), 2, 2).unwrap(), [0xFF, 0xFB]);
    assert_eq!(sim.bytes(S7Area::Marker, 0, 1).unwrap(), [1]);

    // SAFETY (all calls below): a live handle and writable out pointers.
    let cpu = h.json(|o| unsafe { ciplink_get_plc_info(h.0, o) });
    assert_eq!(cpu["order_number"], "6ES7 000-0SIM0-0AB0");
    assert_eq!(cpu["firmware"], "V3.2.6");
    assert_eq!(cpu["module_name"], "Line_CPU");
    assert_eq!(cpu["pdu_size"], 480);
    let info = h.json(|o| unsafe { ciplink_info(h.0, o) });
    assert_eq!(info["module_type"], "CPU SIM-2 PN/DP");
    assert_eq!(
        h.status(|o| unsafe { ciplink_tags(h.0, o) }),
        CiplinkStatus::Unsupported
    );
    assert_eq!(
        h.status(|o| unsafe { ciplink_get_identity(h.0, ptr::null(), o) }),
        CiplinkStatus::Unsupported
    );
    let stats = h.json(|o| unsafe { ciplink_stats(h.0, o) });
    assert!(stats["requests"].as_u64().unwrap() >= 3);
    // SAFETY: a live handle.
    assert_eq!(
        unsafe { ciplink_connection_state(h.0) },
        CiplinkConnectionState::Connected
    );

    // a lost link is a Comm error, and a refused connection fails open
    sim.inject(S7Fault::CloseConnections);
    let names = [cstr("MW10")];
    let ptrs: Vec<*const c_char> = names.iter().map(|c| c.as_ptr()).collect();
    let st = h.status(|o| unsafe { ciplink_read(h.0, ptrs.as_ptr(), 1, o) });
    assert_eq!(st, CiplinkStatus::Comm);
    sim.inject(S7Fault::RefuseConnections);
    assert_eq!(h.open(), CiplinkStatus::Comm);
}
