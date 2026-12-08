//! Tag values and results as JavaScript values.
//!
//! Out (reads): BOOL `boolean`; SINT, INT, DINT, USINT, UINT, UDINT `number`; LINT and ULINT `bigint` (always, so
//! a 64-bit tag has one type whatever its value); REAL and LREAL `number` (NaN and infinities included); strings
//! `string`; raw bytes `Buffer`; arrays `Array`; structures plain objects in member order.
//!
//! In (writes): `boolean`; a `number` that is a safe integer (within ±`Number.MAX_SAFE_INTEGER`) is an integer,
//! any other number a float (the driver range checks it against the tag's type, and accepts integers for REAL). A
//! whole number beyond the safe range may already have lost precision, so as a float it writes to a REAL or LREAL
//! tag but not to an integer one, whose error says to pass a `bigint`; `bigint` (64-bit signed or unsigned) is
//! exact. `string`; a `Date` as its UTC time in the ISO form the S7 drivers take (`toISOString()` without the `Z`);
//! `Buffer` or `Uint8Array` raw bytes; arrays; plain objects for structures. `null` and `undefined` are refused.
//!
//! A write's result echoes the value in the form it was given: an integer passed as a `number` comes back a
//! `number`, so a `bigint` appears only where the caller passed one or a read of the tag would give one.

use ciplink::cip::TagResult;
use ciplink::session::Changes;
use ciplink::{ErrorKind, Value};
use indexmap::IndexMap;
use napi::bindgen_prelude::{
    BigInt, Buffer, FromNapiValue, Object, ToNapiValue, TypeName, Uint8Array, Unknown,
    ValidateNapiValue,
};
use napi::{Env, Result, ValueType, sys};
use std::time::UNIX_EPOCH;

use crate::{invalid, to_json};

/// A value read, converted to JavaScript.
pub struct Out(pub Value);

impl ToNapiValue for Out {
    unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        // SAFETY (whole block): `env` is the live env napi passed us; each conversion makes a new value in it.
        unsafe {
            match val.0 {
                Value::Bool(b) => bool::to_napi_value(env, b),
                Value::SInt(v) => i32::to_napi_value(env, v.into()),
                Value::Int(v) => i32::to_napi_value(env, v.into()),
                Value::DInt(v) => i32::to_napi_value(env, v),
                Value::USInt(v) => u32::to_napi_value(env, v.into()),
                Value::UInt(v) => u32::to_napi_value(env, v.into()),
                Value::UDInt(v) => u32::to_napi_value(env, v),
                Value::LInt(v) => BigInt::to_napi_value(env, BigInt::from(v)),
                Value::ULInt(v) => BigInt::to_napi_value(env, BigInt::from(v)),
                Value::Real(v) => f64::to_napi_value(env, v.into()),
                Value::LReal(v) => f64::to_napi_value(env, v),
                Value::String(s) => String::to_napi_value(env, s),
                Value::Bytes(b) => Buffer::to_napi_value(env, b.into()),
                Value::Array(items) => {
                    Vec::<Out>::to_napi_value(env, items.into_iter().map(Out).collect())
                }
                Value::Struct(members) => {
                    let mut o = Object::new(&Env::from_raw(env))?;
                    for (name, v) in members {
                        o.set(name, Out(v))?;
                    }
                    Object::to_napi_value(env, o)
                }
            }
        }
    }
}

/// A value to write, converted from JavaScript, and whether a `bigint` was in it (at any depth).
pub struct In(pub Value, pub bool);

impl TypeName for In {
    fn type_name() -> &'static str {
        "TagValue"
    }

    fn value_type() -> ValueType {
        ValueType::Unknown
    }
}

impl ValidateNapiValue for In {}

/// `Number.MAX_SAFE_INTEGER`: the largest whole `number` taken as an integer (2^53 - 1; above it a `number` may not
/// be the integer the caller wrote).
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// A float that came from a whole `number` beyond the safe range, at any depth of `value`.
pub(crate) fn has_unsafe_integer(value: &Value) -> bool {
    match value {
        Value::LReal(n) => n.fract() == 0.0 && n.abs() > MAX_SAFE,
        Value::Array(items) => items.iter().any(has_unsafe_integer),
        Value::Struct(members) => members.values().any(has_unsafe_integer),
        _ => false,
    }
}

/// Points the refused writes of an unsafe whole `number` (`unsafe_input[i]`) to `bigint`.
pub(crate) fn hint_bigint(results: &mut [TagResult], unsafe_input: &[bool]) {
    for (r, _) in results.iter_mut().zip(unsafe_input).filter(|(_, u)| **u) {
        if let Some(e) = r.error.as_mut().filter(|e| e.kind == ErrorKind::BadValue) {
            e.message.push_str(
                " (a number beyond Number.MAX_SAFE_INTEGER may not be the integer written: pass a bigint)",
            );
        }
    }
}

/// Gives the values of write results back in the form they were written: the core echoes the value written, and an
/// integer given as a `number` is a `Value::LInt` there, which [`Out`] would make a `bigint`. `from_numbers[i]` is
/// true when the value of `results[i]` held no `bigint`; its integers go back as `number`s (they are safe
/// integers, so exact).
pub(crate) fn echo_numbers(results: &mut [TagResult], from_numbers: &[bool]) {
    fn numbers(v: &mut Value) {
        match v {
            Value::LInt(n) => *v = Value::LReal(*n as f64),
            Value::ULInt(n) => *v = Value::LReal(*n as f64),
            Value::Array(items) => items.iter_mut().for_each(numbers),
            Value::Struct(members) => members.values_mut().for_each(numbers),
            _ => {}
        }
    }
    for (r, _) in results.iter_mut().zip(from_numbers).filter(|(_, n)| **n) {
        if let Some(v) = r.value.as_mut() {
            numbers(v);
        }
    }
}

/// A `Date` as the ISO text the S7 drivers take for their date and time types: its UTC time, `toISOString()`
/// without the `Z` (they have no time zone).
///
/// # Safety
/// `env` is a live env and `v` a `Date` of it.
unsafe fn iso_date(env: sys::napi_env, v: sys::napi_value) -> Result<String> {
    // SAFETY (whole block): the caller passes a live env and a Date of it.
    unsafe {
        let mut ms = 0.0;
        napi::check_status!(sys::napi_get_date_value(env, v, &mut ms))?;
        if ms.is_nan() {
            return Err(invalid("cannot write an invalid Date"));
        }
        let mut f = std::ptr::null_mut();
        napi::check_status!(sys::napi_get_named_property(
            env,
            v,
            c"toISOString".as_ptr(),
            &mut f
        ))?;
        let mut iso = std::ptr::null_mut();
        napi::check_status!(sys::napi_call_function(
            env,
            v,
            f,
            0,
            std::ptr::null(),
            &mut iso
        ))?;
        Ok(String::from_napi_value(env, iso)?
            .trim_end_matches('Z')
            .to_owned())
    }
}

impl FromNapiValue for In {
    unsafe fn from_napi_value(env: sys::napi_env, v: sys::napi_value) -> Result<Self> {
        // SAFETY (whole block): napi passes a live env and a value of it; each cast follows the type checked first.
        unsafe {
            let unknown = Unknown::from_napi_value(env, v)?;
            let mut bigint = false;
            let value = match unknown.get_type()? {
                ValueType::Boolean => Value::Bool(bool::from_napi_value(env, v)?),
                ValueType::Number => {
                    let n = f64::from_napi_value(env, v)?;
                    if n.fract() == 0.0 && n.abs() <= MAX_SAFE {
                        Value::LInt(n as i64)
                    } else {
                        Value::LReal(n)
                    }
                }
                ValueType::BigInt => {
                    bigint = true;
                    let (n, lossless) = BigInt::from_napi_value(env, v)?.get_i128();
                    let out_of_range = || invalid("a bigint value must fit in 64 bits");
                    if !lossless {
                        return Err(out_of_range());
                    }
                    match i64::try_from(n) {
                        Ok(n) => Value::LInt(n),
                        Err(_) => Value::ULInt(u64::try_from(n).map_err(|_| out_of_range())?),
                    }
                }
                ValueType::String => Value::String(String::from_napi_value(env, v)?),
                ValueType::Object => {
                    let mut flag = false;
                    let mut date = false;
                    sys::napi_is_typedarray(env, v, &mut flag);
                    sys::napi_is_date(env, v, &mut date);
                    if flag {
                        Value::Bytes(Uint8Array::from_napi_value(env, v)?.to_vec())
                    } else if date {
                        Value::String(iso_date(env, v)?)
                    } else {
                        sys::napi_is_array(env, v, &mut flag);
                        if flag {
                            let items = Vec::<In>::from_napi_value(env, v)?;
                            bigint = items.iter().any(|i| i.1);
                            Value::Array(items.into_iter().map(|i| i.0).collect())
                        } else {
                            let o = Object::from_napi_value(env, v)?;
                            let keys = Object::keys(&o)?;
                            let mut members = IndexMap::with_capacity(keys.len());
                            for k in keys {
                                let member: Option<In> = o.get(&k)?;
                                let member = member.ok_or_else(|| {
                                    invalid(format!("structure member {k} has no value"))
                                })?;
                                bigint |= member.1;
                                members.insert(k, member.0);
                            }
                            Value::Struct(members)
                        }
                    }
                }
                other => {
                    return Err(invalid(format!(
                        "cannot write a {other} value (use a boolean, number, bigint, string, Buffer, array or object)"
                    )));
                }
            };
            Ok(In(value, bigint))
        }
    }
}

/// A tag result: `{tag, value, type, error, ok}` (the core's `TagResult` shape plus `ok`), `error` being
/// `{message, kind, status, ext, comm}` or null.
pub struct JsTag(pub TagResult);

impl TypeName for JsTag {
    fn type_name() -> &'static str {
        "Tag"
    }

    fn value_type() -> ValueType {
        ValueType::Object
    }
}

impl ToNapiValue for JsTag {
    unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        let r = val.0;
        let mut o = Object::new(&Env::from_raw(env))?;
        o.set("ok", r.is_ok())?;
        o.set("tag", r.tag)?;
        o.set("value", r.value.map(Out))?;
        o.set("type", r.data_type)?;
        o.set("error", r.error.as_ref().map(to_json).transpose()?)?;
        // SAFETY: a value of this env.
        unsafe { Object::to_napi_value(env, o) }
    }
}

/// Tag results.
pub(crate) fn tags(results: Vec<TagResult>) -> Vec<JsTag> {
    results.into_iter().map(JsTag).collect()
}

/// A subscription's batch: `{time (ms since 1970), results, dropped}`.
pub struct JsChanges(pub Changes);

impl TypeName for JsChanges {
    fn type_name() -> &'static str {
        "Changes"
    }

    fn value_type() -> ValueType {
        ValueType::Object
    }
}

impl ToNapiValue for JsChanges {
    unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
        let c = val.0;
        let ms = c
            .time
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        let mut o = Object::new(&Env::from_raw(env))?;
        o.set("time", ms)?;
        o.set("results", tags(c.results))?;
        o.set("dropped", c.dropped as f64)?;
        // SAFETY: a value of this env.
        unsafe { Object::to_napi_value(env, o) }
    }
}
