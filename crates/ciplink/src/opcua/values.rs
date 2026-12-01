//! OPC UA built-in types to and from [`Value`], and status codes to errors.

use async_opcua::types::{
    Array, ByteString, DateTime, Guid, LocalizedText, NodeId, StatusCode, UAString, Variant,
    VariantScalarTypeId, XmlElement,
};

use crate::{CommKind, Error, ErrorKind, TagError, Value};

/// The name of a built-in type, as a result's `data_type`.
pub(crate) fn type_name(t: VariantScalarTypeId) -> &'static str {
    use VariantScalarTypeId as T;
    match t {
        T::Boolean => "Boolean",
        T::SByte => "SByte",
        T::Byte => "Byte",
        T::Int16 => "Int16",
        T::UInt16 => "UInt16",
        T::Int32 => "Int32",
        T::UInt32 => "UInt32",
        T::Int64 => "Int64",
        T::UInt64 => "UInt64",
        T::Float => "Float",
        T::Double => "Double",
        T::String => "String",
        T::DateTime => "DateTime",
        T::Guid => "Guid",
        T::ByteString => "ByteString",
        T::XmlElement => "XmlElement",
        T::NodeId => "NodeId",
        T::ExpandedNodeId => "ExpandedNodeId",
        T::StatusCode => "StatusCode",
        T::QualifiedName => "QualifiedName",
        T::LocalizedText => "LocalizedText",
        T::ExtensionObject => "ExtensionObject",
        T::DataValue => "DataValue",
        T::Variant => "Variant",
        T::DiagnosticInfo => "DiagnosticInfo",
    }
}

/// The built-in type a DataType node id stands for: `i=1` to `i=25` in namespace 0.
pub(crate) fn builtin(data_type: &NodeId) -> Option<VariantScalarTypeId> {
    if data_type.namespace != 0 {
        return None;
    }
    let id = data_type.as_u32()?;
    VariantScalarTypeId::try_from(id).ok()
}

/// A scalar or array value: the [`Value`] and its type name (`"Double"`, `"Int32[3]"`, `"Double[2,3]"`).
pub(crate) fn decode(v: &Variant) -> Result<(Value, String), TagError> {
    match v {
        Variant::Array(a) => {
            let items = a.values.iter().map(scalar).collect::<Result<Vec<_>, _>>()?;
            let dims = match &a.dimensions {
                Some(d) if d.len() > 1 => {
                    d.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
                }
                _ => items.len().to_string(),
            };
            Ok((
                Value::Array(items),
                format!("{}[{dims}]", type_name(a.value_type)),
            ))
        }
        Variant::Variant(inner) => decode(inner),
        other => {
            let value = scalar(other)?;
            let name = other.scalar_type_id().map_or("Variant", type_name);
            Ok((value, name.to_string()))
        }
    }
}

fn text(s: &UAString) -> String {
    s.as_ref().to_string()
}

fn scalar(v: &Variant) -> Result<Value, TagError> {
    Ok(match v {
        Variant::Boolean(b) => Value::Bool(*b),
        Variant::SByte(x) => Value::SInt(*x),
        Variant::Byte(x) => Value::USInt(*x),
        Variant::Int16(x) => Value::Int(*x),
        Variant::UInt16(x) => Value::UInt(*x),
        Variant::Int32(x) => Value::DInt(*x),
        Variant::UInt32(x) => Value::UDInt(*x),
        Variant::Int64(x) => Value::LInt(*x),
        Variant::UInt64(x) => Value::ULInt(*x),
        Variant::Float(x) => Value::Real(*x),
        Variant::Double(x) => Value::LReal(*x),
        Variant::String(s) => Value::String(text(s)),
        Variant::XmlElement(s) => Value::String(s.to_string()),
        Variant::LocalizedText(t) => Value::String(text(&t.text)),
        Variant::QualifiedName(q) => Value::String(text(&q.name)),
        Variant::DateTime(d) => Value::String(d.to_rfc3339()),
        Variant::Guid(g) => Value::String(g.to_string()),
        Variant::NodeId(n) => Value::String(n.to_string()),
        Variant::ExpandedNodeId(n) => Value::String(n.to_string()),
        Variant::StatusCode(s) => Value::UDInt(s.bits()),
        Variant::ByteString(b) => Value::Bytes(b.value.clone().unwrap_or_default()),
        Variant::Variant(inner) => return decode(inner).map(|(v, _)| v),
        Variant::Array(_) => return decode(v).map(|(v, _)| v),
        Variant::Empty => {
            return Err(TagError::new("the value is null", ErrorKind::Other));
        }
        Variant::ExtensionObject(_) | Variant::DataValue(_) | Variant::DiagnosticInfo(_) => {
            let name = v.scalar_type_id().map_or("Variant", type_name);
            return Err(TagError::new(
                format!("{name} values are not supported"),
                ErrorKind::BadRequest,
            ));
        }
    })
}

/// The built-in type a write of `value` gets when the node's type is unknown.
pub(crate) fn natural_type(value: &Value) -> Option<VariantScalarTypeId> {
    use VariantScalarTypeId as T;
    Some(match value {
        Value::Bool(_) => T::Boolean,
        Value::SInt(_) => T::SByte,
        Value::USInt(_) => T::Byte,
        Value::Int(_) => T::Int16,
        Value::UInt(_) => T::UInt16,
        Value::DInt(_) => T::Int32,
        Value::UDInt(_) => T::UInt32,
        Value::LInt(_) => T::Int64,
        Value::ULInt(_) => T::UInt64,
        Value::Real(_) => T::Float,
        Value::LReal(_) => T::Double,
        Value::String(_) => T::String,
        Value::Bytes(_) => T::ByteString,
        Value::Array(items) => return items.first().and_then(natural_type),
        Value::Struct(_) => return None,
    })
}

fn bad_value(value: &Value, t: VariantScalarTypeId) -> TagError {
    TagError::new(
        format!("{} does not fit {}", value.py_repr(), type_name(t)),
        ErrorKind::BadValue,
    )
}

fn int<T: TryFrom<i128>>(value: &Value, t: VariantScalarTypeId) -> Result<T, TagError> {
    value
        .as_i128()
        .and_then(|v| T::try_from(v).ok())
        .ok_or_else(|| bad_value(value, t))
}

/// `value` as a variant of built-in type `t`: an `Array` value becomes an array of `t`.
pub(crate) fn encode(value: &Value, t: VariantScalarTypeId) -> Result<Variant, TagError> {
    if let Value::Array(items) = value {
        let values = items
            .iter()
            .map(|item| encode_scalar(item, t))
            .collect::<Result<Vec<_>, _>>()?;
        let array = Array::new(t, values)
            .map_err(|e| TagError::new(format!("{e:?}"), ErrorKind::BadValue))?;
        return Ok(Variant::Array(Box::new(array)));
    }
    encode_scalar(value, t)
}

fn encode_scalar(value: &Value, t: VariantScalarTypeId) -> Result<Variant, TagError> {
    use VariantScalarTypeId as T;
    let string = || match value {
        Value::String(s) => Ok(s.as_str()),
        _ => Err(bad_value(value, t)),
    };
    Ok(match t {
        T::Boolean => Variant::Boolean(value.as_bool().ok_or_else(|| bad_value(value, t))?),
        T::SByte => Variant::SByte(int(value, t)?),
        T::Byte => Variant::Byte(int(value, t)?),
        T::Int16 => Variant::Int16(int(value, t)?),
        T::UInt16 => Variant::UInt16(int(value, t)?),
        T::Int32 => Variant::Int32(int(value, t)?),
        T::UInt32 => Variant::UInt32(int(value, t)?),
        T::Int64 => Variant::Int64(int(value, t)?),
        T::UInt64 => Variant::UInt64(int(value, t)?),
        T::StatusCode => Variant::StatusCode(StatusCode::from(int::<u32>(value, t)?)),
        T::Float => {
            let x = value.as_f64().ok_or_else(|| bad_value(value, t))?;
            if x.is_finite() && x.abs() > f64::from(f32::MAX) {
                return Err(bad_value(value, t));
            }
            Variant::Float(x as f32)
        }
        T::Double => Variant::Double(value.as_f64().ok_or_else(|| bad_value(value, t))?),
        T::String => Variant::String(UAString::from(string()?)),
        T::XmlElement => Variant::XmlElement(XmlElement::from(string()?)),
        T::LocalizedText => Variant::LocalizedText(Box::new(LocalizedText::new("", string()?))),
        T::DateTime => Variant::DateTime(Box::new(
            DateTime::parse_from_rfc3339(string()?).map_err(|_| bad_value(value, t))?,
        )),
        T::Guid => Variant::Guid(Box::new(
            string()?.parse::<Guid>().map_err(|_| bad_value(value, t))?,
        )),
        T::NodeId => Variant::NodeId(Box::new(
            string()?
                .parse::<NodeId>()
                .map_err(|_| bad_value(value, t))?,
        )),
        T::ByteString => match value {
            Value::Bytes(b) => Variant::ByteString(ByteString::from(b.clone())),
            _ => return Err(bad_value(value, t)),
        },
        other => {
            return Err(TagError::new(
                format!("writing {} values is not supported", type_name(other)),
                ErrorKind::BadRequest,
            ));
        }
    })
}

/// `"BadNodeIdUnknown (0x80340000)"`.
pub(crate) fn status_text(code: StatusCode) -> String {
    format!("{} (0x{:08X})", code.sub_code().name(), code.bits())
}

/// The error of a bad status on one node.
pub(crate) fn status_error(code: StatusCode) -> TagError {
    let kind = match code.sub_code().name() {
        "BadNodeIdUnknown" | "BadAttributeIdInvalid" | "BadIndexRangeNoData" => ErrorKind::NotFound,
        "BadNodeIdInvalid"
        | "BadIndexRangeInvalid"
        | "BadWriteNotSupported"
        | "BadNodeClassInvalid" => ErrorKind::BadRequest,
        "BadNotReadable"
        | "BadNotWritable"
        | "BadUserAccessDenied"
        | "BadSecurityModeInsufficient" => ErrorKind::Access,
        "BadTypeMismatch" | "BadOutOfRange" | "BadDataEncodingInvalid" => ErrorKind::BadValue,
        "BadTooManyOperations" | "BadResourceUnavailable" | "BadServerHalted" => ErrorKind::Refused,
        _ => ErrorKind::Device,
    };
    TagError::new(status_text(code), kind)
}

/// The CommError of a failed service call (the whole request).
pub(crate) fn comm_error(err: &async_opcua::types::Error) -> Error {
    let code = err.status();
    Error::comm(
        comm_kind(code),
        format!("OPC UA: {} {err}", status_text(code)),
    )
}

/// The CommError of a status alone (a failed connect or reconnect).
pub(crate) fn comm_status(code: StatusCode) -> Error {
    Error::comm(comm_kind(code), format!("OPC UA: {}", status_text(code)))
}

fn comm_kind(code: StatusCode) -> CommKind {
    match code.sub_code().name() {
        "BadTimeout" | "BadRequestTimeout" => CommKind::Timeout,
        "BadNotConnected"
        | "BadConnectionClosed"
        | "BadSecureChannelClosed"
        | "BadServerNotConnected"
        | "BadCommunicationError"
        | "BadSessionClosed"
        | "BadSessionIdInvalid"
        | "BadSecureChannelIdInvalid"
        | "BadDisconnect" => CommKind::Lost,
        "BadTcpEndpointUrlInvalid" | "BadConnectionRejected" | "BadServerUriInvalid" => {
            CommKind::Connect
        }
        "BadIdentityTokenInvalid"
        | "BadIdentityTokenRejected"
        | "BadUserAccessDenied"
        | "BadTooManySessions" => CommKind::Refused,
        name if name.starts_with("BadCertificate")
            || name.starts_with("BadSecurity")
            || name == "BadNonceInvalid" =>
        {
            CommKind::Tls
        }
        _ => CommKind::Protocol,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_map_both_ways() {
        let cases = [
            (Variant::Boolean(true), Value::Bool(true), "Boolean"),
            (Variant::SByte(-1), Value::SInt(-1), "SByte"),
            (Variant::Byte(2), Value::USInt(2), "Byte"),
            (Variant::Int16(-3), Value::Int(-3), "Int16"),
            (Variant::UInt16(4), Value::UInt(4), "UInt16"),
            (Variant::Int32(-5), Value::DInt(-5), "Int32"),
            (Variant::UInt32(6), Value::UDInt(6), "UInt32"),
            (Variant::Int64(-7), Value::LInt(-7), "Int64"),
            (Variant::UInt64(8), Value::ULInt(8), "UInt64"),
            (Variant::Float(1.5), Value::Real(1.5), "Float"),
            (Variant::Double(2.5), Value::LReal(2.5), "Double"),
            (Variant::from("x"), Value::String("x".into()), "String"),
            (
                Variant::ByteString(ByteString::from(vec![1u8, 2])),
                Value::Bytes(vec![1, 2]),
                "ByteString",
            ),
        ];
        for (variant, value, name) in cases {
            assert_eq!(decode(&variant), Ok((value.clone(), name.to_string())));
            let t = variant.scalar_type_id().expect("scalar");
            assert_eq!(encode(&value, t), Ok(variant));
        }
    }

    #[test]
    fn arrays_carry_their_length_or_dimensions() {
        let a = Variant::from(vec![1i32, 2, 3]);
        assert_eq!(
            decode(&a),
            Ok((
                Value::Array(vec![Value::DInt(1), Value::DInt(2), Value::DInt(3)]),
                "Int32[3]".to_string()
            ))
        );
        let mut m =
            Array::new(VariantScalarTypeId::Double, vec![Variant::Double(0.0); 6]).expect("array");
        m.dimensions = Some(vec![2, 3]);
        let (_, name) = decode(&Variant::Array(Box::new(m))).expect("decode");
        assert_eq!(name, "Double[2,3]");
        let back = encode(
            &Value::Array(vec![Value::LInt(1), Value::LInt(2), Value::LInt(3)]),
            VariantScalarTypeId::Int32,
        );
        assert_eq!(back, Ok(a));
    }

    #[test]
    fn writes_are_range_checked() {
        let t = VariantScalarTypeId::Byte;
        assert_eq!(
            encode(&Value::LInt(256), t).map_err(|e| e.kind),
            Err(ErrorKind::BadValue)
        );
        assert_eq!(
            encode(&Value::LReal(1.0), VariantScalarTypeId::Int32).map_err(|e| e.kind),
            Err(ErrorKind::BadValue)
        );
        assert_eq!(
            encode(&Value::LReal(1e39), VariantScalarTypeId::Float).map_err(|e| e.kind),
            Err(ErrorKind::BadValue)
        );
        assert_eq!(
            encode(&Value::LInt(1), VariantScalarTypeId::Boolean),
            Ok(Variant::Boolean(true))
        );
        assert_eq!(
            encode(&Value::LInt(3), VariantScalarTypeId::Double),
            Ok(Variant::Double(3.0))
        );
    }

    #[test]
    fn dates_are_rfc3339_strings() {
        let d = DateTime::ymd_hms(2026, 11, 18, 16, 34, 46);
        let (value, name) = decode(&Variant::from(d)).expect("decode");
        assert_eq!(name, "DateTime");
        let Value::String(text) = &value else {
            panic!("{value:?}")
        };
        assert!(text.starts_with("2026-11-18T16:34:46"), "{text}");
        assert_eq!(
            encode(&value, VariantScalarTypeId::DateTime),
            Ok(Variant::from(d))
        );
    }

    #[test]
    fn null_and_structures_are_errors() {
        assert_eq!(
            decode(&Variant::Empty).map_err(|e| e.kind),
            Err(ErrorKind::Other)
        );
        assert_eq!(
            builtin(&NodeId::new(0, 11u32)),
            Some(VariantScalarTypeId::Double)
        );
        assert_eq!(builtin(&NodeId::new(2, 11u32)), None);
        assert_eq!(builtin(&NodeId::new(0, 294u32)), None);
    }

    #[test]
    fn status_codes_classify() {
        assert_eq!(
            status_error(StatusCode::BadNodeIdUnknown).kind,
            ErrorKind::NotFound
        );
        assert_eq!(
            status_error(StatusCode::BadNotWritable).kind,
            ErrorKind::Access
        );
        assert_eq!(
            status_error(StatusCode::BadTypeMismatch).kind,
            ErrorKind::BadValue
        );
        assert!(
            status_error(StatusCode::BadNodeIdUnknown)
                .message
                .starts_with("BadNodeIdUnknown (0x8034")
        );
    }
}
