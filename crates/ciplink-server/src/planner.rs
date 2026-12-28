//! The server's side of the read planner ([`ciplink::planner`]): the shapes of its [`Catalog`] and the run of a
//! plan against a [`Plc`], queued writes between its packets.

use std::collections::HashMap;

use ciplink::cip::TagResult;
pub use ciplink::planner::*;

use crate::plc::{Catalog, Kind, Node, Plc, atomic_size};

impl Shapes for Catalog {
    fn shape(&self, name: &str) -> Option<Shape> {
        self.info(name).map(|node| self.node_shape(node))
    }
}

impl Catalog {
    fn node_shape(&self, node: &Node) -> Shape {
        let atomic = node.kind == Kind::Atomic;
        let whole = self.struct_size(node);
        let size = if atomic {
            atomic_size(&node.type_name)
        } else {
            whole.or(node.structure_size)
        };
        Shape {
            instance_id: node.instance_id,
            dims: node.dims.len(),
            bytes: size.unwrap_or(4),
            structure: !atomic,
            whole: whole.is_some(),
            bools: node.bool_array() || node.type_name == "BOOL",
            // the elements of a BOOL array and of bit strings are bits
            run: atomic
                && size.is_some()
                && !matches!(
                    node.type_name.as_str(),
                    "BOOL" | "BYTE" | "WORD" | "DWORD" | "LWORD"
                ),
        }
    }
}

/// Runs a plan split in chunks, one `plc.read` per chunk; `between(plc, partial results)` runs after every chunk
/// but the last (the worker publishes those results and runs queued writes there), and its results are left out
/// of the returned ones. Returns (results by tag, names of failed group reads, read services sent). The members
/// of failed group reads are read one by one after the last chunk, so no value is ever wrong. Err = a lost
/// connection from `plc.read`, or an error from `between`.
#[allow(clippy::type_complexity)]
pub fn execute(
    plc: &mut dyn Plc,
    chunks: &[Vec<Read>],
    between: &mut dyn FnMut(&mut dyn Plc, HashMap<String, TagResult>) -> Result<(), String>,
) -> Result<(HashMap<String, TagResult>, Vec<String>, usize), String> {
    let mut out = HashMap::new();
    let mut retry: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut services = 0;
    for (n, chunk) in chunks.iter().enumerate() {
        let names: Vec<&str> = chunk.iter().map(|r| r.name.as_str()).collect();
        let results = if names.is_empty() {
            Vec::new()
        } else {
            plc.read(&names)?
        };
        services += names.len();
        let mut part = HashMap::new();
        for (read, result) in chunk.iter().zip(results) {
            if let [(tag, None)] = read.members.as_slice() {
                part.insert(tag.clone(), result);
                continue;
            }
            if result.error.is_some() {
                failed.push(read.name.clone());
                retry.extend(read.members.iter().map(|(t, _)| t.clone()));
                continue;
            }
            for (tag, path) in &read.members {
                let Some(path) = path else {
                    part.insert(tag.clone(), result.clone());
                    continue;
                };
                match result.value.as_ref().and_then(|v| dig(v, path)) {
                    Some(value) => {
                        let sliced = TagResult {
                            tag: tag.clone(),
                            value: Some(value),
                            data_type: None,
                            error: None,
                        };
                        part.insert(tag.clone(), sliced);
                    }
                    None => {
                        if !failed.contains(&read.name) {
                            failed.push(read.name.clone());
                        }
                        retry.push(tag.clone());
                    }
                }
            }
        }
        if n + 1 < chunks.len() {
            between(&mut *plc, part)?;
        } else {
            out.extend(part);
        }
    }
    if !retry.is_empty() {
        let names: Vec<&str> = retry.iter().map(String::as_str).collect();
        let results = plc.read(&names)?;
        out.extend(retry.iter().cloned().zip(results));
    }
    Ok((out, failed, services + retry.len()))
}

#[cfg(test)]
mod tests {
    //! Ports of ciplink-tagserver's tests/test_planner.py, on the same fake controller (crate::testing, its
    //! conftest.py).

    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashSet};

    use ciplink::{ErrorKind, TagError, Value};
    use indexmap::IndexMap;

    use super::*;
    use crate::plc::TypeDef;
    use crate::testing::{Fake, atomic, plant, st, station, strct, udt};

    // -------------------------------------------------------------------------------------------- controller

    fn dints(size: u64) -> TypeDef {
        udt(
            size,
            vec![("A", atomic("DINT", &[])), ("B", atomic("DINT", &[]))],
            None,
        )
    }

    /// conftest.py's plant plus the arrays and the Tank struct of test_planner.py, and these tags and types.
    fn fake_with(tags: Vec<(&str, Node)>, types: Vec<(&str, TypeDef)>) -> Fake {
        let fake = Fake::default();
        {
            let mut f = fake.lock();
            plant(&mut f);
            let real = || atomic("REAL", &[]);
            let tank = vec![
                ("Level", real()),
                ("Temp", real()),
                ("Valve", atomic("BOOL", &[])),
            ];
            let more_types = [("Tank", udt(12, tank, None))].into_iter().chain(types);
            for (name, t) in more_types {
                f.types.insert(name.to_owned(), t);
            }
            let more_tags = [
                ("Trend", atomic("REAL", &[16])),
                ("Long", atomic("REAL", &[1000])),
                ("BoolArr", atomic("DWORD", &[32])), // ciplink's BOOL[32]
                ("Tank", strct("Tank", 12, &[4])),
                ("Grid", atomic("DINT", &[4, 4])),
            ];
            for (name, node) in more_tags.into_iter().chain(tags) {
                f.tags.insert(name.to_owned(), node);
            }
            let b = Value::Bool;
            let tank = |i: i32| {
                st(vec![
                    ("Level", Value::Real(i as f32 * 10.0)),
                    ("Temp", Value::Real(20.0 + i as f32)),
                    ("Valve", b(i % 2 == 0)),
                ])
            };
            let trend = (0..16).map(|i| Value::Real(i as f32 / 2.0));
            f.set("Trend", Value::Array(trend.collect()));
            f.set(
                "Long",
                Value::Array((0..1000).map(|i| Value::Real(i as f32)).collect()),
            );
            f.set(
                "BoolArr",
                Value::Array((0..32).map(|i| b(i % 3 == 0)).collect()),
            );
            f.set("Tank", Value::Array((0..4).map(tank).collect()));
        }
        fake
    }

    fn planner_fake() -> Fake {
        fake_with(vec![], vec![])
    }

    fn catalog_with(tags: Vec<(&str, Node)>, types: Vec<(&str, TypeDef)>) -> Catalog {
        fake_with(tags, types).lock().catalog()
    }

    fn catalog() -> Catalog {
        catalog_with(vec![], vec![])
    }

    fn blob(size: u64) -> Catalog {
        catalog_with(
            vec![("Blob1", strct("Blob", size, &[]))],
            vec![("Blob", dints(size))],
        )
    }

    /// A read error the controller reports.
    fn device(message: &str) -> TagError {
        TagError::new(message, ErrorKind::Device)
    }

    // -------------------------------------------------------------------------------------------- helpers

    type Grouped = BTreeMap<String, Vec<String>>;
    type Got = HashMap<String, (Option<Value>, Option<TagError>)>;
    type Together<'a> = Option<&'a dyn Fn(&str) -> bool>;

    fn owned(tags: &[&str]) -> Vec<String> {
        tags.iter().map(|t| (*t).to_owned()).collect()
    }

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|t| (*t).to_owned()).collect()
    }

    fn grouped(reads: Vec<Read>) -> Grouped {
        reads
            .into_iter()
            .map(|r| {
                let mut tags: Vec<String> = r.members.into_iter().map(|(t, _)| t).collect();
                tags.sort();
                (r.name, tags)
            })
            .collect()
    }

    /// {read name: sorted requested tags it serves}
    fn reads_with(
        c: &Catalog,
        tags: &[&str],
        whole_max: u64,
        no_group: &[&str],
        budget: usize,
        together: Together,
    ) -> Grouped {
        grouped(plan(
            &owned(tags),
            c,
            whole_max,
            &set(no_group),
            budget,
            together,
        ))
    }

    fn reads(c: &Catalog, tags: &[&str]) -> Grouped {
        reads_with(c, tags, 1500, &[], 4000, None)
    }

    fn expect(pairs: &[(&str, &[&str])]) -> Grouped {
        pairs
            .iter()
            .map(|(name, tags)| ((*name).to_owned(), owned(tags)))
            .collect()
    }

    fn plain(tags: &[&str]) -> Grouped {
        tags.iter()
            .map(|t| ((*t).to_owned(), vec![(*t).to_owned()]))
            .collect()
    }

    fn got(results: HashMap<String, TagResult>) -> Got {
        results
            .into_iter()
            .map(|(t, r)| (t, (r.value, r.error)))
            .collect()
    }

    /// What reading each tag on its own gives.
    fn direct(fake: &Fake, tags: &[&str]) -> Got {
        let results = fake.plc().read(tags).expect("read");
        got(owned(tags).into_iter().zip(results).collect())
    }

    /// Plans, chunks and executes `tags`: (results of every chunk, failed group reads, services).
    fn run(fake: &Fake, tags: &[&str], together: Together) -> (Got, Vec<String>, usize) {
        let c = fake.lock().catalog();
        let parts = chunks(
            plan(&owned(tags), &c, 1500, &set(&[]), 4000, together),
            &c,
            4000,
        );
        let mut given = HashMap::new();
        let (out, failed, services) = execute(&mut fake.plc(), &parts, &mut |_, part| {
            given.extend(part);
            Ok(())
        })
        .expect("execute");
        given.extend(out);
        (got(given), failed, services)
    }

    fn sizes(names: &[&str], c: &Catalog) -> Vec<(usize, usize)> {
        names.iter().map(|n| read_size(n, c)).collect()
    }

    // -------------------------------------------------------------------------------------------- tests

    #[test]
    fn tokenize_splits_names_and_refuses_what_is_never_grouped() {
        let toks = |name: &str| {
            tokenize(name).map(|t| t.into_iter().map(|t| (t.text, t.key)).collect::<Vec<_>>())
        };
        let n = |s: &str| Tok::Name(s.into());
        let expected = vec![
            ("Arr".into(), n("Arr")),
            ("[3]".into(), Tok::Index(3)),
            (".Status".into(), n("Status")),
            (".Ready".into(), n("Ready")),
        ];
        assert_eq!(toks("Arr[3].Status.Ready"), Some(expected));
        let expected = vec![
            ("Program:Station1.Motor".into(), n("Program:Station1.Motor")),
            (".Speed".into(), n("Speed")),
        ];
        assert_eq!(toks("Program:Station1.Motor.Speed"), Some(expected));
        assert_eq!(
            toks("M[1,2].X").expect("tokens")[1],
            ("[1,2]".into(), Tok::Multi(vec![1, 2]))
        );
        for never in ["X.Count.5", "X{3}", "X..Y", "[1]", "Program:Main", ""] {
            assert_eq!(toks(never), None, "{never}");
        }
    }

    #[test]
    fn groups_members_and_merges_child_groups_into_the_parent() {
        let c = catalog();
        assert_eq!(
            reads(&c, &["Line1.Motor.Speed", "Line1.Motor.Current", "Speed"]),
            expect(&[
                ("Line1.Motor", &["Line1.Motor.Current", "Line1.Motor.Speed"]),
                ("Speed", &["Speed"])
            ])
        );
        // Line1.Motor (40 B) first, then Line1 (200 B) takes it and two more: 4 reads -> 1
        let tags = [
            "Line1.Motor.Speed",
            "Line1.Motor.Current",
            "Line1.Ready",
            "Line1.Data[2]",
            "Speed",
        ];
        let line1: &[&str] = &[
            "Line1.Data[2]",
            "Line1.Motor.Current",
            "Line1.Motor.Speed",
            "Line1.Ready",
        ];
        assert_eq!(
            reads(&c, &tags),
            expect(&[("Line1", line1), ("Speed", &["Speed"])])
        );
        let tags = ["Line1.Motor.Speed", "Line2.Motor.Speed"]; // no common struct
        assert_eq!(reads(&c, &tags), plain(&tags));
    }

    #[test]
    fn array_elements_and_program_tags() {
        let tags = [
            "Arr[3].Motor.Speed",
            "Arr[3].Ready",
            "Arr[1].Ready",
            "Program:Station1.Motor.Speed",
            "Program:Station1.Motor.Running",
        ];
        let program: &[&str] = &[
            "Program:Station1.Motor.Running",
            "Program:Station1.Motor.Speed",
        ];
        assert_eq!(
            reads(&catalog(), &tags),
            expect(&[
                ("Arr[3]", &["Arr[3].Motor.Speed", "Arr[3].Ready"]),
                ("Program:Station1.Motor", program),
                ("Arr[1].Ready", &["Arr[1].Ready"]), // a whole array is never read for its elements
            ])
        );
    }

    #[test]
    fn whole_max_bytes_caps_the_struct_size() {
        let c = blob(300);
        let tags = ["Blob1.A", "Blob1.B"];
        assert_eq!(reads(&c, &tags), expect(&[("Blob1", &tags)]));
        assert_eq!(reads_with(&c, &tags, 299, &[], 4000, None), plain(&tags));
        let tags = ["Line1.Motor.Speed", "Line1.Ready"];
        assert_eq!(reads_with(&c, &tags, 100, &[], 4000, None), plain(&tags));
    }

    #[test]
    fn extra_reply_bytes_per_read_saved_threshold() {
        // reply: size + 10 whole vs 2 x (4 + 8) plain, so 450 extra bytes for one saved read at 464
        let tags = ["Blob1.A", "Blob1.B"];
        assert_eq!(reads(&blob(464), &tags), expect(&[("Blob1", &tags)]));
        assert_eq!(reads(&blob(465), &tags), plain(&tags));
        // a big struct is fine when it saves enough reads (Big1 is 4000 B, never with the default cap)
        assert_eq!(
            reads_with(&catalog(), &["Big1.A", "Big1.B"], 5000, &[], 4000, None).len(),
            2
        );
    }

    #[test]
    fn a_group_never_adds_a_packet() {
        let c = catalog();
        let tags = ["Line1.Motor.Speed", "Line1.Motor.Current"];
        let plain_sizes: Vec<_> = tags
            .iter()
            .map(|t| (request_size(t, &c), reply_size(c.shape(t))))
            .collect();
        let group = [(
            request_size("Line1.Motor", &c),
            reply_size(c.shape("Line1.Motor")),
        )];
        let plain_reply: usize = plain_sizes.iter().map(|s| s.1).sum();
        let plain_request: usize = plain_sizes.iter().map(|s| s.0).sum();
        assert!(group[0].1 > plain_reply); // the whole read is the bigger reply
        let budget = (52 + plain_reply).max(30 + plain_request) + 10; // room for the plain reads,
        assert!(52 + group[0].1 > budget); // not for the whole reply
        assert_eq!(packets(&plain_sizes, budget), 1);
        assert_eq!(packets(&group, budget), 2 + 2); // fragmented: version checks around
        assert_eq!(reads_with(&c, &tags, 1500, &[], budget, None), plain(&tags));
        assert_eq!(
            reads(&c, &tags),
            expect(&[("Line1.Motor", &[tags[1], tags[0]])])
        );
    }

    #[test]
    fn packet_estimate_packs_in_order() {
        assert_eq!(packets(&[(30, 1000); 3], 4000), 1);
        assert_eq!(packets(&[(30, 1000); 4], 4000), 2); // 52 bytes of reply overhead per packet
        assert_eq!(packets(&[(30, 5000)], 4000), 2 + 2); // fragmented, with a version check before and after
        assert_eq!(packets(&[], 4000), 0);
    }

    #[test]
    fn aois_are_read_whole_only_when_the_probe_allows() {
        let c = catalog();
        assert_eq!(reads(&c, &["Valve1.Open", "Valve1.EnableIn"]).len(), 2); // whole read refused
        let tags = ["Pump1.Run", "Pump1.Speed"];
        assert_eq!(reads(&c, &tags), expect(&[("Pump1", &tags)]));
        assert_eq!(reads(&c, &["Cell1.Mode", "Cell1.Step"]).len(), 2); // holds such an AOI
        let tags = ["Cell1.Valve.Open", "Cell1.Mode"];
        assert_eq!(reads(&c, &tags), plain(&tags));
    }

    #[test]
    fn never_grouped() {
        // Line1.Bits[3] is an element of a BOOL array: never sliced out of Line1
        let tags = [
            "Line1.Motor.Count.0",
            "Line1.Motor.Count.2",
            "Line1.Data{2}",
            "Line1.Motor.Speed",
            "Line1.Bits[3]",
            "Line1.Data",
            "Name1.LEN",
            "Name1.DATA",
            "Nope.A",
            "Nope.B",
        ];
        assert_eq!(reads(&catalog(), &tags), plain(&tags));
    }

    #[test]
    fn requested_struct_is_the_group_read() {
        let c = catalog();
        let tags = ["Line1.Motor", "Line1.Motor.Speed", "Line1.Motor.Running"];
        let mut sorted = tags;
        sorted.sort_unstable();
        assert_eq!(reads(&c, &tags), expect(&[("Line1.Motor", &sorted)]));
        // also when it is too big to be chosen otherwise
        assert_eq!(
            reads(&c, &["Big1", "Big1.A"]),
            expect(&[("Big1", &["Big1", "Big1.A"])])
        );
        // and it joins a bigger group when there is one anyway
        let tags = ["Line1.Motor", "Line1.Motor.Speed", "Line1.Ready"];
        assert_eq!(reads(&c, &tags), expect(&[("Line1", &tags)]));
    }

    #[test]
    fn sliced_values_are_what_member_reads_give() {
        let fake = planner_fake();
        let tags = [
            "Line1.Motor.Speed",
            "line1.motor.current",
            "Line1.Ready",
            "Line1.Data[2]",
            "Arr[3].Motor.Speed",
            "Arr[3].Data[0]",
            "Program:Station1.Motor.Speed",
            "Program:Station1.Motor.Count",
            "Line2.Motor",
            "Line2.Motor.Running",
            "Pump1.Speed",
            "Pump1.Run",
            "Speed",
            "Count.1",
            "Nope",
        ];
        let (got, failed, services) = run(&fake, &tags, None);
        assert_eq!(got, direct(&fake, &tags));
        assert!(failed.is_empty());
        // Line1, Arr[3], Program:Station1.Motor, Line2.Motor, Pump1, Speed, Count.1, Nope
        assert_eq!(services, 8);
    }

    #[test]
    fn group_error_falls_back_to_member_reads() {
        let fake = planner_fake();
        fake.lock()
            .errors
            .insert("Line1.Motor".into(), device("General error"));
        let tags = ["Line1.Motor.Speed", "Line1.Motor.Current", "Speed"];
        let (got, failed, services) = run(&fake, &tags, None);
        assert_eq!(
            fake.lock().reads[1],
            owned(&["Line1.Motor.Speed", "Line1.Motor.Current"])
        );
        assert_eq!(got, direct(&fake, &tags));
        assert_eq!((failed, services), (owned(&["Line1.Motor"]), 4));
        // once known bad, it isn't read whole again; the next struct up still can be
        let c = catalog();
        assert_eq!(
            reads_with(&c, &tags, 1500, &["line1.motor"], 4000, None),
            expect(&[
                ("Line1", &["Line1.Motor.Current", "Line1.Motor.Speed"]),
                ("Speed", &["Speed"])
            ])
        );
        assert_eq!(
            reads_with(&c, &tags, 1500, &["line1.motor", "line1"], 4000, None),
            plain(&tags)
        );
    }

    #[test]
    fn slice_failure_falls_back() {
        let fake = planner_fake();
        if let Some(Value::Struct(line1)) = fake.lock().values.get_mut("Line1") {
            line1.insert("Motor".into(), Value::DInt(5)); // the whole read no longer holds the member
        }
        fake.lock()
            .values
            .insert("Line1.Motor.Speed".into(), Value::Real(1.0));
        fake.lock()
            .values
            .insert("Line1.Motor.Current".into(), Value::Real(2.0));
        let (got, failed, _) = run(
            &fake,
            &["Line1.Motor.Speed", "Line1.Ready", "Line1.Motor.Current"],
            None,
        );
        assert_eq!(got["Line1.Motor.Speed"], (Some(Value::Real(1.0)), None));
        assert_eq!(got["Line1.Motor.Current"], (Some(Value::Real(2.0)), None));
        assert_eq!(failed, owned(&["Line1"]));
    }

    #[test]
    fn array_runs() {
        let bit_strings = vec![
            ("Words", atomic("WORD", &[10])),
            ("Bytes", atomic("BYTE", &[10])),
        ];
        let c = catalog_with(bit_strings, vec![]);
        assert_eq!(
            reads(&c, &["Trend[3]", "Trend[4]", "Trend[7]", "Speed"]),
            expect(&[
                ("Trend[3]{5}", &["Trend[3]", "Trend[4]", "Trend[7]"]),
                ("Speed", &["Speed"])
            ])
        );
        // a member array: the run is cheaper than the whole struct
        assert_eq!(
            reads(
                &c,
                &[
                    "Line1.Data[0]",
                    "Line1.Data[3]",
                    "Arr[2].Data[1]",
                    "Arr[2].Data[2]"
                ]
            ),
            expect(&[
                ("Line1.Data[0]{4}", &["Line1.Data[0]", "Line1.Data[3]"]),
                ("Arr[2].Data[1]{2}", &["Arr[2].Data[1]", "Arr[2].Data[2]"]),
            ])
        );
        // never runs: BOOL bits, bit string elements (new in the Rust port), struct elements, members of
        // elements, 2-D, whole arrays, a single element
        let never: [&[&str]; 9] = [
            &["BoolArr[1]", "BoolArr[2]"],
            &["Line1.Bits[0]", "Line1.Bits[1]"],
            &["Words[1]", "Words[2]"],
            &["Bytes[1]", "Bytes[2]"],
            &["Tank[1].Level", "Tank[2].Level"],
            &["Grid[1,1]", "Grid[1,2]"],
            &["Trend", "Trend[1]"],
            &["Trend[5]", "Speed"],
            &["Arr[1]", "Arr[2]"],
        ];
        for tags in never {
            assert_eq!(reads(&c, tags), plain(tags), "{tags:?}");
        }
        // a run that failed is not used again, nor is anything of a failed array
        let tags = ["Trend[3]", "Trend[4]"];
        assert_eq!(
            reads_with(&c, &tags, 1500, &["trend[3]{2}"], 4000, None).len(),
            2
        );
        assert_eq!(reads_with(&c, &tags, 1500, &["trend"], 4000, None).len(), 2);
    }

    #[test]
    fn array_run_cost_rule() {
        let c = catalog();
        // REAL: (last + 1) * 4 + 8 reply bytes vs 2 x 12 plain: 440 extra bytes for one saved read at 113
        for (last, grouped) in [(113, true), (114, false)] {
            let last_tag = format!("Long[{last}]");
            let tags = ["Long[0]", last_tag.as_str()];
            let run = BTreeMap::from([(format!("Long[0]{{{}}}", last + 1), owned(&tags))]);
            assert_eq!(reads(&c, &tags) == run, grouped, "{last}");
        }
        // far apart elements make separate runs
        assert_eq!(
            reads(&c, &["Long[0]", "Long[1]", "Long[500]", "Long[502]"]),
            expect(&[
                ("Long[0]{2}", &["Long[0]", "Long[1]"]),
                ("Long[500]{3}", &["Long[500]", "Long[502]"])
            ])
        );
    }

    #[test]
    fn array_run_never_adds_a_packet() {
        let c = catalog();
        let tags = ["Trend[0]", "Trend[15]"];
        let plain_sizes = sizes(&tags, &c);
        let whole = sizes(&["Trend[0]{16}"], &c);
        assert_eq!((whole[0].1, plain_sizes[0].1), (16 * 4 + 8, 12));
        assert_eq!(
            (packets(&plain_sizes, 100), packets(&whole, 100)),
            (1, 2 + 2)
        );
        assert_eq!(reads_with(&c, &tags, 1500, &[], 100, None), plain(&tags));
        assert_eq!(reads(&c, &tags), expect(&[("Trend[0]{16}", &tags)]));
    }

    #[test]
    fn array_run_values_are_sliced() {
        let fake = planner_fake();
        let tags = [
            "Trend[3]",
            "Trend[4]",
            "Trend[7]",
            "Line1.Data[0]",
            "Line1.Data[3]",
            "Line1.Ready",
            "Speed",
        ];
        let (got, failed, services) = run(&fake, &tags, None);
        assert_eq!(got, direct(&fake, &tags));
        assert!(failed.is_empty());
        assert_eq!(got["Trend[7]"], (Some(Value::Real(3.5)), None));
        assert_eq!(services, 3); // Trend run, Line1 (it took the Data run), Speed
        // the run now reads past the end: its members are read one by one
        fake.lock().values.insert(
            "Trend".into(),
            Value::Array(vec![Value::Real(1.0), Value::Real(2.0)]),
        );
        let (got, failed, _) = run(&fake, &["Trend[0]", "Trend[1]", "Trend[3]"], None);
        assert_eq!(failed, owned(&["Trend[0]{4}"]));
        assert_eq!(got["Trend[1]"], (Some(Value::Real(2.0)), None));
        assert_eq!(
            got["Trend[3]"].1.as_ref().map(|e| e.kind),
            Some(ErrorKind::NotFound)
        );
    }

    #[test]
    fn together_reads_a_struct_whole() {
        let c = catalog();
        let all = |_: &str| true;
        let line1 = |p: &str| p == "Line1";
        let tags = ["Line1.Motor.Speed", "Line1.Ready"];
        assert_eq!(reads_with(&c, &tags, 100, &[], 4000, None), plain(&tags));
        assert_eq!(
            reads_with(&c, &tags, 100, &[], 4000, Some(&line1)),
            expect(&[("Line1", &tags)])
        );
        // regardless of cost; outermost first; never for one tag or a struct over one packet
        let tags = ["Blob1.A", "Blob1.B"];
        assert_eq!(
            reads_with(&blob(3000), &tags, 1500, &[], 4000, Some(&all)),
            expect(&[("Blob1", &tags)])
        );
        let tags = ["Line1.Motor.Speed", "Line1.Motor.Current", "Line1.Ready"];
        assert_eq!(
            reads_with(&c, &tags, 1500, &[], 4000, Some(&all)),
            expect(&[(
                "Line1",
                &["Line1.Motor.Current", "Line1.Motor.Speed", "Line1.Ready"]
            )])
        );
        let two = ["Line1.Motor.Speed", "Speed"];
        assert_eq!(
            reads_with(&c, &two, 1500, &[], 4000, Some(&all)),
            plain(&two)
        );
        let big = ["Big1.A", "Big1.B"];
        assert_eq!(
            reads_with(&c, &big, 1500, &[], 4000, Some(&all)),
            plain(&big)
        );
        let seen = RefCell::new(Vec::new());
        let record = |p: &str| {
            seen.borrow_mut().push(p.to_owned());
            false
        };
        reads_with(
            &c,
            &["Arr[1].Motor.Speed", "Arr[1].Motor.Count"],
            1500,
            &[],
            4000,
            Some(&record),
        );
        assert_eq!(seen.into_inner(), owned(&["Arr[1]", "Arr[1].Motor"]));
        // a failed together read falls back to its members like any group
        let fake = planner_fake();
        fake.lock()
            .errors
            .insert("Line1".into(), device("General error"));
        let (got, failed, _) = run(&fake, &tags, Some(&line1));
        assert_eq!(failed, owned(&["Line1"]));
        assert_eq!(got, direct(&fake, &tags));
    }

    #[test]
    fn chunks_are_one_packet_each() {
        let c = catalog();
        let mut tags = owned(&["Line1.Motor.Speed", "Line2.Motor.Speed"]);
        tags.extend((0..16).step_by(5).map(|i| format!("Trend[{i}]")));
        tags.extend((0..5).map(|i| format!("Arr[{i}].Ready")));
        tags.extend(owned(&["Speed", "Count", "Name1", "Big1", "Flags"]));
        let budget = 200;
        let planned = plan(&tags, &c, 1500, &set(&[]), budget, None);
        let parts = chunks(planned.clone(), &c, budget);
        let mut flat: Vec<Read> = parts.iter().flatten().cloned().collect();
        let mut sorted = planned;
        flat.sort();
        sorted.sort();
        assert_eq!(flat, sorted);
        assert_eq!(parts.len(), 3);
        // as ciplink: the fragmented read after the others
        let big1 = Read {
            name: "Big1".into(),
            members: vec![("Big1".into(), None)],
        };
        assert_eq!(parts[2], vec![big1]);
        let part_sizes: Vec<Vec<(usize, usize)>> = parts
            .iter()
            .map(|part| part.iter().map(|r| read_size(&r.name, &c)).collect())
            .collect();
        let big = packets(&sizes(&["Big1"], &c), budget); // fragmented: alone, several packets
        let all: Vec<(usize, usize)> = part_sizes.iter().flatten().copied().collect();
        assert!(big > 1);
        assert_eq!(parts.len(), packets(&all, budget) - big + 1);
        for (part, size) in parts.iter().zip(&part_sizes) {
            assert!(
                packets(size, budget) == 1 || part.iter().map(|r| r.name.as_str()).eq(["Big1"])
            );
        }
        assert!(chunks(Vec::new(), &c, PACKET_BYTES).is_empty());
    }

    #[test]
    fn a_fragmented_read_does_not_split_the_reads_around_it() {
        let sizes = [(30, 100), (30, 5000), (30, 100)];
        assert_eq!(packets(&sizes, 4000), 5); // one packet for both small reads
        assert_eq!(pack(&sizes, 4000).0, vec![vec![0, 2], vec![1]]);
    }

    #[test]
    fn read_size_of_ranges() {
        let c = catalog_with(vec![("Bits", atomic("DWORD", &[128]))], vec![]); // ciplink's BOOL[128]
        let station = reply_size(c.shape("Arr")); // structure_size + 10
        assert_eq!(read_size("Arr{4}", &c).1, 4 * (station - 10) + 10);
        assert_eq!(read_size("Bits{64}", &c).1, 2 * 4 + 8);
        assert_eq!(read_size("Trend[2]{3}", &c).1, 3 * 4 + 8);
    }

    #[test]
    fn between_runs_after_each_chunk_but_the_last() {
        let fake = planner_fake();
        let c = fake.lock().catalog();
        let tags = [
            "Line1.Motor.Speed",
            "Line1.Motor.Current",
            "Speed",
            "Count",
            "Trend[1]",
            "Trend[2]",
            "Flags",
            "Name1",
        ];
        let planned = plan(&owned(&tags), &c, 1500, &set(&[]), 100, None);
        let count = planned.len();
        let parts = chunks(planned, &c, 100);
        assert!(parts.len() >= 3);
        let log = fake.clone();
        let mut given = HashMap::new();
        let (out, failed, services) = execute(&mut fake.plc(), &parts, &mut |_, part| {
            let mut names: Vec<String> = part.keys().cloned().collect();
            names.sort();
            log.lock().events.push(("between".into(), names));
            given.extend(part);
            Ok(())
        })
        .expect("execute");
        let mut expected = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            expected.push((
                "read".to_owned(),
                part.iter().map(|r| r.name.clone()).collect(),
            ));
            if i + 1 < parts.len() {
                let mut names: Vec<String> = part
                    .iter()
                    .flat_map(|r| r.members.iter().map(|(t, _)| t.clone()))
                    .collect();
                names.sort();
                expected.push(("between".to_owned(), names));
            }
        }
        assert_eq!(fake.lock().events, expected);
        assert!(out.keys().all(|t| !given.contains_key(t)));
        given.extend(out);
        assert_eq!(given.keys().cloned().collect::<HashSet<_>>(), set(&tags));
        assert_eq!(got(given), direct(&fake, &tags));
        assert_eq!((services, failed.len()), (count, 0));
    }

    #[test]
    fn failed_group_is_read_after_the_last_chunk() {
        let fake = planner_fake();
        let c = fake.lock().catalog();
        fake.lock()
            .errors
            .insert("Line1.Motor".into(), device("General error"));
        let tags = [
            "Line1.Motor.Speed",
            "Line1.Motor.Current",
            "Speed",
            "Count",
            "Flags",
            "Name1",
        ];
        let parts = chunks(plan(&owned(&tags), &c, 1500, &set(&[]), 150, None), &c, 150);
        assert!(parts.len() >= 2 && parts[0][0].name == "Line1.Motor");
        let mut given = HashMap::new();
        let (out, failed, _) = execute(&mut fake.plc(), &parts, &mut |_, part| {
            given.extend(part);
            Ok(())
        })
        .expect("execute");
        let sent = fake.lock().reads.clone();
        assert_eq!(sent.len(), parts.len() + 1);
        assert_eq!(
            sent.last(),
            Some(&owned(&["Line1.Motor.Speed", "Line1.Motor.Current"]))
        );
        assert_eq!(failed, owned(&["Line1.Motor"]));
        assert!(out.contains_key("Line1.Motor.Speed") && !given.contains_key("Line1.Motor.Speed"));
        given.extend(out);
        assert_eq!(got(given), direct(&fake, &tags));
    }

    #[test]
    fn execute_takes_a_plain_plan_or_nothing() {
        let fake = planner_fake();
        let c = fake.lock().catalog();
        let planned = plan(
            &owned(&["Speed", "Count"]),
            &c,
            1500,
            &set(&[]),
            PACKET_BYTES,
            None,
        );
        let mut never =
            |_: &mut dyn Plc, _| -> Result<(), String> { panic!("one chunk: no between") };
        let (out, failed, services) =
            execute(&mut fake.plc(), &[planned], &mut never).expect("execute");
        let values: HashMap<String, Option<Value>> =
            out.into_iter().map(|(t, r)| (t, r.value)).collect();
        let expected = HashMap::from([
            ("Speed".to_owned(), Some(Value::LReal(3.5))),
            ("Count".to_owned(), Some(Value::DInt(9))),
        ]);
        assert_eq!(values, expected);
        assert_eq!((failed.len(), services), (0, 2));
        let (out, failed, services) = execute(&mut fake.plc(), &[], &mut never).expect("execute");
        assert!(out.is_empty() && failed.is_empty() && services == 0);
    }

    #[test]
    fn execute_passes_on_a_lost_connection() {
        let fake = planner_fake();
        let parts = vec![vec![Read {
            name: "Speed".into(),
            members: vec![("Speed".into(), None)],
        }]];
        fake.lock().fail = true;
        let result = execute(&mut fake.plc(), &parts, &mut |_, _| Ok(()));
        assert_eq!(result, Err("fake: connection lost".into()));
    }

    #[test]
    fn request_size_follows_the_instance_id_and_assumes_16_bits() {
        let tag = |id| Node {
            instance_id: Some(id),
            ..atomic("DINT", &[])
        };
        let tags = [("small", tag(5)), ("mid", tag(300)), ("big", tag(70000))];
        let tags = tags.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        let c = Catalog::new(serde_json::Value::Null, tags, IndexMap::new());
        let got: Vec<usize> = ["small", "mid", "big"]
            .iter()
            .map(|n| request_size(&format!("{n}.Level"), &c))
            .collect();
        assert_eq!(got, vec![18, 20, 22]);
        assert_eq!(request_size("Motor7.Level", &c), 20); // unknown: 16 bits
    }

    #[test]
    fn a_run_that_turns_fragmented_is_not_taken_for_free() {
        let tags = IndexMap::from([("Trend".to_owned(), atomic("REAL", &[2000]))]);
        let c = Catalog::new(serde_json::Value::Null, tags, IndexMap::new());
        let tags: Vec<String> = (0..1000)
            .step_by(2)
            .map(|i| format!("Trend[{i}]"))
            .collect();
        // ciplink sends it as check, 2 fragments, check: more than the 2 packets of plain reads
        assert_eq!(packets(&sizes(&["Trend[0]{999}"], &c), 4000), 2 + 2);
        assert_eq!(
            plan(&tags, &c, 1500, &set(&[]), 4000, None).len(),
            tags.len()
        );
    }

    /// Plans of many tag sets, budgets and options as text, one line per read: what the planner gave when this
    /// test was written. `UPDATE_GOLDEN=1` writes the file again (only for an intended change of the plans).
    #[test]
    fn plans_match_the_golden_file() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/planner_golden.txt");
        let c = catalog_with(
            vec![
                ("Words", atomic("WORD", &[10])),
                ("Blob1", strct("Blob", 464, &[])),
            ],
            vec![("Blob", dints(464))],
        );
        let mut every: Vec<String> = Vec::new();
        for base in ["Line1", "Line2", "Arr[0]", "Arr[3]", "Program:Station1"] {
            every.push(format!("{base}.Motor.Speed"));
            every.push(format!("{base}.Motor.Current"));
            every.push(format!("{base}.Motor.Count"));
            every.push(format!("{base}.Ready"));
            every.push(format!("{base}.Data[1]"));
            every.push(format!("{base}.Data[3]"));
            every.push(format!("{base}.Motor"));
        }
        every.extend((0..16).step_by(3).map(|i| format!("Trend[{i}]")));
        every.extend((0..1000).step_by(97).map(|i| format!("Long[{i}]")));
        every.extend(owned(&[
            "Speed",
            "Count",
            "Flags",
            "Name1",
            "Big1",
            "Big1.A",
            "Big1.B",
            "Valve1.Open",
            "Pump1.Run",
            "Pump1.Speed",
            "Cell1.Mode",
            "Cell1.Step",
            "Cell1.Valve.Open",
            "Tank[1].Level",
            "Tank[2].Temp",
            "Grid[1,1]",
            "Grid[1,2]",
            "BoolArr[3]",
            "Words[1]",
            "Words[2]",
            "Blob1.A",
            "Blob1.B",
            "Count.1",
            "Line1.Data{2}",
            "Nope.A",
            "Nope.B",
            "X..Y",
            "Line1.Bits[3]",
        ]));
        let sets: Vec<Vec<String>> = vec![
            every.clone(),
            every.iter().step_by(2).cloned().collect(),
            every.iter().skip(1).step_by(3).cloned().collect(),
            every.iter().rev().cloned().collect(),
            every
                .iter()
                .filter(|t| t.starts_with("Line1"))
                .cloned()
                .collect(),
            every
                .iter()
                .filter(|t| t.starts_with("Arr"))
                .cloned()
                .collect(),
            every.iter().filter(|t| t.contains('[')).cloned().collect(),
        ];
        let some = |p: &str| p.starts_with("Line") || p == "Arr[3]";
        let all = |_: &str| true;
        let options: [(u64, &[&str], usize, Together); 7] = [
            (1500, &[], 4000, None),
            (100, &[], 4000, None),
            (5000, &[], 4000, None),
            (1500, &["line1.motor", "trend"], 4000, None),
            (1500, &[], 500, None),
            (1500, &[], 4000, Some(&some)),
            (300, &[], 2000, Some(&all)),
        ];
        let mut text = String::new();
        for (s, tags) in sets.iter().enumerate() {
            for (o, (whole_max, no_group, budget, together)) in options.iter().enumerate() {
                text.push_str(&format!("# set {s} options {o}\n"));
                let reads = plan(tags, &c, *whole_max, &set(no_group), *budget, *together);
                for (n, part) in chunks(reads, &c, *budget).iter().enumerate() {
                    for read in part {
                        text.push_str(&format!("{n} {} {:?}\n", read.name, read.members));
                    }
                }
            }
        }
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::write(&path, &text).expect("write the golden file");
        }
        let golden = std::fs::read_to_string(&path).expect("golden file");
        assert!(
            golden.replace("\r\n", "\n") == text,
            "plans differ from {}",
            path.display()
        );
    }

    #[test]
    fn dig_slices_members_ignoring_case_and_elements() {
        let value = station(1);
        let path = [Key::Member("motor".into()), Key::Member("SPEED".into())];
        assert_eq!(dig(&value, &path), Some(Value::LReal(1.5)));
        assert_eq!(
            dig(&value, &[Key::Member("Data".into()), Key::Index(3)]),
            Some(Value::DInt(4))
        );
        assert_eq!(
            dig(&value, &[Key::Member("Data".into()), Key::Index(4)]),
            None
        );
        assert_eq!(dig(&value, &[Key::Index(0)]), None); // not an array
        assert_eq!(dig(&Value::DInt(5), &[Key::Member("Speed".into())]), None); // not a struct
        assert_eq!(dig(&value, &[]), Some(value.clone()));
    }
}
