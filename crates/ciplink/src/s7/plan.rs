//! Splitting tags into S7ANY items and packing items into requests that fit the negotiated PDU size.

use std::ops::Range;

use super::address::{Address, Area, S7Type};
use super::pdu::{
    ACK_HEADER, Item, JOB_HEADER, read_reply_item_len, read_request_len, transport, write_item_len,
};

/// What one request may hold.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The negotiated PDU size.
    pub pdu: usize,
    /// Most items in one request.
    pub max_items: usize,
}

/// The data length field of a byte item is in bits (16 bits wide): at most this many bytes per item.
const MAX_ITEM_BYTES: usize = 8190;

impl Limits {
    /// Most data bytes of one item of a Read Var reply.
    pub fn max_read_bytes(&self) -> usize {
        self.pdu
            .saturating_sub(ACK_HEADER + 2 + 4)
            .clamp(2, MAX_ITEM_BYTES)
    }

    /// Most data bytes of one item of a Write Var request.
    pub fn max_write_bytes(&self) -> usize {
        self.pdu
            .saturating_sub(JOB_HEADER + 2 + 12 + 4)
            .clamp(2, MAX_ITEM_BYTES)
    }
}

fn base(address: &Address) -> (u8, u16) {
    (address.area.code(), address.area.db())
}

/// The items that read `address`, each at most `max_bytes` of data: one bit item for a BOOL, byte items for
/// everything else (a BOOL array: the bytes its bits span), timer or counter items for those areas.
pub fn read_items(address: &Address, max_bytes: usize) -> Vec<Item> {
    let (area, db) = base(address);
    match (address.area, address.bit) {
        (Area::Timer | Area::Counter, _) => {
            let ts = if address.area == Area::Timer {
                transport::TIMER
            } else {
                transport::COUNTER
            };
            let per = (max_bytes / 2).max(1);
            (0..usize::from(address.count))
                .step_by(per)
                .map(|k| Item {
                    area,
                    db,
                    transport: ts,
                    count: per.min(usize::from(address.count) - k) as u16,
                    address: address.start + k as u32,
                })
                .collect()
        }
        (_, Some(bit)) if address.count == 1 => vec![Item {
            area,
            db,
            transport: transport::BIT,
            count: 1,
            address: address.start * 8 + u32::from(bit),
        }],
        _ => byte_items(area, db, address.start, address.byte_len(), max_bytes),
    }
}

fn byte_items(area: u8, db: u16, start: u32, len: usize, max_bytes: usize) -> Vec<Item> {
    (0..len)
        .step_by(max_bytes)
        .map(|offset| Item {
            area,
            db,
            transport: transport::BYTE,
            count: max_bytes.min(len - offset) as u16,
            address: (start + offset as u32) * 8,
        })
        .collect()
}

/// The items of a write of `data` (from [`encode`](super::value::encode)) to `address`, each with its bytes:
/// one bit item per BOOL, timer / counter items, byte items of at most `max_bytes` for everything else.
pub fn write_items(address: &Address, data: &[u8], max_bytes: usize) -> Vec<(Item, Vec<u8>)> {
    let (area, db) = base(address);
    if let (S7Type::Bool, Some(bit)) = (address.data_type, address.bit) {
        let first = address.start * 8 + u32::from(bit);
        return data
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let item = Item {
                    area,
                    db,
                    transport: transport::BIT,
                    count: 1,
                    address: first + i as u32,
                };
                (item, vec![*b])
            })
            .collect();
    }
    if let S7Type::String(_) | S7Type::WString(_) = address.data_type {
        return string_items(address, data, max_bytes);
    }
    let items = match address.area {
        Area::Timer | Area::Counter => read_items(address, max_bytes),
        _ => byte_items(area, db, address.start, data.len(), max_bytes),
    };
    let mut at = 0;
    items
        .into_iter()
        .map(|item| {
            let n = item.bytes();
            let bytes = data[at..at + n].to_vec();
            at += n;
            (item, bytes)
        })
        .collect()
}

/// A STRING / WSTRING write leaves each element's max-length field alone (the CPU's own value, which may differ
/// from the address's) and sends only its current length and characters.
fn string_items(address: &Address, data: &[u8], max_bytes: usize) -> Vec<(Item, Vec<u8>)> {
    let (area, db) = base(address);
    let size = address.data_type.size();
    let mut out = Vec::new();
    for (k, element) in data.chunks(size).enumerate() {
        let (header, len) = match address.data_type {
            S7Type::String(_) => (1, 1 + usize::from(element[1])),
            _ => (
                2,
                2 + 2 * usize::from(u16::from_be_bytes([element[2], element[3]])),
            ),
        };
        let bytes = &element[header..header + len];
        let start = address.start + (k * size + header) as u32;
        let mut at = 0;
        for item in byte_items(area, db, start, bytes.len(), max_bytes) {
            let n = item.bytes();
            out.push((item, bytes[at..at + n].to_vec()));
            at += n;
        }
    }
    out
}

/// Consecutive groups of `items` that each fit one Read Var request and its reply.
pub fn pack_reads(items: &[Item], limits: Limits) -> Vec<Range<usize>> {
    pack(items.len(), limits, ACK_HEADER + 2, |n, reply, i| {
        let grown = reply + read_reply_item_len(items[i].bytes());
        (read_request_len(n + 1) <= limits.pdu && grown <= limits.pdu).then_some(grown)
    })
}

/// Consecutive groups of items with `lengths` data bytes that each fit one Write Var request.
pub fn pack_writes(lengths: &[usize], limits: Limits) -> Vec<Range<usize>> {
    pack(lengths.len(), limits, JOB_HEADER + 2, |_, request, i| {
        let grown = request + write_item_len(lengths[i]);
        (grown <= limits.pdu).then_some(grown)
    })
}

/// Greedy packing: `fits(items so far, size so far, next)` is the size with the next item, None if it does not
/// fit. A group always takes at least one item.
fn pack(
    len: usize,
    limits: Limits,
    empty: usize,
    fits: impl Fn(usize, usize, usize) -> Option<usize>,
) -> Vec<Range<usize>> {
    let mut groups = Vec::new();
    let mut start = 0;
    let mut size = empty;
    for i in 0..len {
        let n = i - start;
        match fits(n, size, i).filter(|_| n < limits.max_items.max(1)) {
            Some(grown) => size = grown,
            None if n == 0 => size = fits(0, empty, i).unwrap_or(empty),
            None => {
                groups.push(start..i);
                start = i;
                size = fits(0, empty, i).unwrap_or(empty);
            }
        }
    }
    if start < len {
        groups.push(start..len);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Address {
        Address::parse(s).expect("address")
    }

    const PDU240: Limits = Limits {
        pdu: 240,
        max_items: 20,
    };

    #[test]
    fn item_limits_of_a_240_byte_pdu() {
        assert_eq!(PDU240.max_read_bytes(), 222);
        assert_eq!(PDU240.max_write_bytes(), 212);
    }

    #[test]
    fn a_long_read_is_split_into_items() {
        let items = read_items(&a("DB1.DBD0:REAL{100}"), 222);
        assert_eq!(
            items
                .iter()
                .map(|i| (i.count, i.address))
                .collect::<Vec<_>>(),
            [(222, 0), (178, 222 * 8)]
        );
        let bit = read_items(&a("DB1.DBX3.5"), 222);
        assert_eq!((bit[0].transport, bit[0].address), (transport::BIT, 29));
        let bits = read_items(&a("M1.6{4}"), 222);
        assert_eq!(
            (bits[0].transport, bits[0].count, bits[0].address),
            (transport::BYTE, 2, 8)
        );
        let timers = read_items(&a("T10{200}"), 222);
        assert_eq!(
            timers
                .iter()
                .map(|i| (i.count, i.address))
                .collect::<Vec<_>>(),
            [(111, 10), (89, 121)]
        );
    }

    #[test]
    fn writes_split_bools_into_bits_and_bytes_into_chunks() {
        let w = write_items(&a("Q0.7{3}"), &[1, 0, 1], 212);
        assert_eq!(
            w.iter().map(|(i, d)| (i.address, d[0])).collect::<Vec<_>>(),
            [(7, 1), (8, 0), (9, 1)]
        );
        let mut data = vec![254, 254];
        data.extend([b'x'; 254]);
        let w = write_items(&a("DB2.DBB0:STRING[254]"), &data, 212);
        // the max-length byte is not written
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].0.address, w[0].1[0]), (8, 254));
        assert_eq!((w[1].0.address, w[1].1.len()), (213 * 8, 43));
    }

    #[test]
    fn string_array_writes_skip_each_max_length() {
        let w = write_items(
            &a("MB10:STRING[3]{2}"),
            &[3, 1, b'a', 0, 0, 3, 2, b'b', b'c'],
            212,
        );
        assert_eq!(
            w.iter()
                .map(|(i, d)| (i.address / 8, d.clone()))
                .collect::<Vec<_>>(),
            [(11, vec![1, b'a']), (16, vec![2, b'b', b'c'])]
        );
        let w = write_items(&a("MB0:WSTRING[2]"), &[0, 2, 0, 1, 0, b'x'], 212);
        assert_eq!((w[0].0.address, w[0].1.clone()), (16, vec![0, 1, 0, b'x']));
    }

    #[test]
    fn reads_pack_by_item_count_and_reply_size() {
        let small: Vec<Item> = (0..45)
            .flat_map(|i| read_items(&a(&format!("MW{}", i * 2)), 222))
            .collect();
        // 19 items make a request of 10 + 2 + 19 * 12 = 240 bytes, a 20th would not fit
        let groups = pack_reads(
            &small,
            Limits {
                max_items: 100,
                ..PDU240
            },
        );
        assert_eq!(groups[0], 0..19);
        let groups = pack_reads(&small, PDU240);
        assert_eq!(groups, [0..19, 19..38, 38..45]);
        let ten = Limits {
            max_items: 10,
            ..PDU240
        };
        assert_eq!(pack_reads(&small, ten).len(), 5);
        // reply size: 14 + 2 * (4 + 100) = 222 fits, a third does not
        let big: Vec<Item> = (0..3)
            .flat_map(|i| read_items(&a(&format!("DB1.DBB{}:STRING[98]", i * 100)), 222))
            .collect();
        assert_eq!(pack_reads(&big, PDU240), [0..2, 2..3]);
    }

    #[test]
    fn writes_pack_by_request_size() {
        assert_eq!(pack_writes(&[100, 100], PDU240), [0..1, 1..2]);
        assert_eq!(pack_writes(&[2; 30], PDU240), [0..12, 12..24, 24..30]);
        assert_eq!(pack_writes(&[212], PDU240).len(), 1);
    }
}
