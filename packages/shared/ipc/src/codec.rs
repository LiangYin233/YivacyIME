//! Compact self-describing binary Serde wire encoding and decoding for Yivacy local IPC channels.
//!
//! Frames carry a 4-byte big-endian payload length prefix matching
//! [`crate::FRAME_HEADER_BYTES`], bounded by [`crate::MAX_REQUEST_BYTES`].

use crate::candidate::{
    CandidateIntent, CandidateItem, CandidateSnapshot, CandidateSnapshotRef, CandidateStateUpdate,
    ScreenRect, UiClientMessage, UiServerMessage,
};
use crate::engine::{
    is_zero_u32, CandidateUpdateKind, EngineRequest, EngineRequestEnvelope, EngineResponse,
    EngineResponseEnvelope, SessionView,
};
use crate::{ProtocolErrorCode, FRAME_HEADER_BYTES, MAX_REQUEST_BYTES};
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant,
};
use serde::{Deserialize, Serialize};
use std::fmt;

const TAG_NONE: u8 = 0x00;
const TAG_FALSE: u8 = 0x01;
const TAG_TRUE: u8 = 0x02;
const TAG_UINT: u8 = 0x03;
const TAG_NINT: u8 = 0x04;
const TAG_F32: u8 = 0x05;
const TAG_F64: u8 = 0x06;
const TAG_STR: u8 = 0x07;
const TAG_BYTES: u8 = 0x08;
const TAG_SEQ: u8 = 0x09;
const TAG_SEQ_BEGIN: u8 = 0x0c;
const TAG_MAP_BEGIN: u8 = 0x0d;
const TAG_END: u8 = 0x0e;
const MAX_DECODE_DEPTH: u8 = 32;

#[derive(Debug)]
struct CodecError(ProtocolErrorCode);

impl From<CodecError> for ProtocolErrorCode {
    fn from(error: CodecError) -> Self {
        error.0
    }
}

impl fmt::Display for CodecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "ipc codec error ({})", self.0.as_u32())
    }
}

impl std::error::Error for CodecError {}

impl ser::Error for CodecError {
    fn custom<T: fmt::Display>(_msg: T) -> Self {
        Self(ProtocolErrorCode::InvalidPayload)
    }
}

impl de::Error for CodecError {
    fn custom<T: fmt::Display>(_msg: T) -> Self {
        Self(ProtocolErrorCode::InvalidPayload)
    }
}

fn write_var_u64(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(((value as u8) & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn write_len_prefixed_bytes(out: &mut Vec<u8>, tag: u8, bytes: &[u8]) {
    out.push(tag);
    write_var_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct Serializer<'a> {
    out: &'a mut Vec<u8>,
}

impl<'a> Serializer<'a> {
    fn write_signed(&mut self, value: i64) {
        if value >= 0 {
            self.out.push(TAG_UINT);
            write_var_u64(self.out, value as u64);
        } else {
            self.out.push(TAG_NINT);
            write_var_u64(self.out, !(value as u64));
        }
    }
}

struct SeqSerializer<'a> {
    out: &'a mut Vec<u8>,
    terminated: bool,
}

impl SerializeSeq for SeqSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
        value.serialize(Serializer { out: self.out })
    }

    fn end(self) -> Result<(), CodecError> {
        if self.terminated {
            self.out.push(TAG_END);
        }
        Ok(())
    }
}

impl SerializeTuple for SeqSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<(), CodecError> {
        SerializeSeq::end(self)
    }
}

impl SerializeTupleStruct for SeqSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<(), CodecError> {
        SerializeSeq::end(self)
    }
}

struct TupleVariantSerializer<'a> {
    out: &'a mut Vec<u8>,
}

impl SerializeTupleVariant for TupleVariantSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
        value.serialize(Serializer { out: self.out })
    }

    fn end(self) -> Result<(), CodecError> {
        self.out.push(TAG_END);
        self.out.push(TAG_END);
        Ok(())
    }
}

struct MapSerializer<'a> {
    out: &'a mut Vec<u8>,
    extra_end: bool,
}

impl SerializeMap for MapSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), CodecError> {
        key.serialize(Serializer { out: self.out })
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), CodecError> {
        value.serialize(Serializer { out: self.out })
    }

    fn end(self) -> Result<(), CodecError> {
        self.out.push(TAG_END);
        if self.extra_end {
            self.out.push(TAG_END);
        }
        Ok(())
    }
}

impl SerializeStruct for MapSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), CodecError> {
        write_len_prefixed_bytes(self.out, TAG_STR, key.as_bytes());
        value.serialize(Serializer { out: self.out })
    }

    fn end(self) -> Result<(), CodecError> {
        SerializeMap::end(self)
    }
}

impl SerializeStructVariant for MapSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), CodecError> {
        SerializeStruct::serialize_field(self, key, value)
    }

    fn end(self) -> Result<(), CodecError> {
        SerializeMap::end(self)
    }
}

impl<'a> ser::Serializer for Serializer<'a> {
    type Ok = ();
    type Error = CodecError;
    type SerializeSeq = SeqSerializer<'a>;
    type SerializeTuple = SeqSerializer<'a>;
    type SerializeTupleStruct = SeqSerializer<'a>;
    type SerializeTupleVariant = TupleVariantSerializer<'a>;
    type SerializeMap = MapSerializer<'a>;
    type SerializeStruct = MapSerializer<'a>;
    type SerializeStructVariant = MapSerializer<'a>;

    fn serialize_bool(self, v: bool) -> Result<(), CodecError> {
        self.out.push(if v { TAG_TRUE } else { TAG_FALSE });
        Ok(())
    }

    fn serialize_i8(mut self, v: i8) -> Result<(), CodecError> {
        self.write_signed(i64::from(v));
        Ok(())
    }

    fn serialize_i16(mut self, v: i16) -> Result<(), CodecError> {
        self.write_signed(i64::from(v));
        Ok(())
    }

    fn serialize_i32(mut self, v: i32) -> Result<(), CodecError> {
        self.write_signed(i64::from(v));
        Ok(())
    }

    fn serialize_i64(mut self, v: i64) -> Result<(), CodecError> {
        self.write_signed(v);
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<(), CodecError> {
        self.out.push(TAG_UINT);
        write_var_u64(self.out, u64::from(v));
        Ok(())
    }

    fn serialize_u16(self, v: u16) -> Result<(), CodecError> {
        self.out.push(TAG_UINT);
        write_var_u64(self.out, u64::from(v));
        Ok(())
    }

    fn serialize_u32(self, v: u32) -> Result<(), CodecError> {
        self.out.push(TAG_UINT);
        write_var_u64(self.out, u64::from(v));
        Ok(())
    }

    fn serialize_u64(self, v: u64) -> Result<(), CodecError> {
        self.out.push(TAG_UINT);
        write_var_u64(self.out, v);
        Ok(())
    }

    fn serialize_f32(self, v: f32) -> Result<(), CodecError> {
        self.out.push(TAG_F32);
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_f64(self, v: f64) -> Result<(), CodecError> {
        self.out.push(TAG_F64);
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_char(self, v: char) -> Result<(), CodecError> {
        let mut buf = [0u8; 4];
        self.serialize_str(v.encode_utf8(&mut buf))
    }

    fn serialize_str(self, v: &str) -> Result<(), CodecError> {
        write_len_prefixed_bytes(self.out, TAG_STR, v.as_bytes());
        Ok(())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<(), CodecError> {
        write_len_prefixed_bytes(self.out, TAG_BYTES, v);
        Ok(())
    }

    fn serialize_none(self) -> Result<(), CodecError> {
        self.out.push(TAG_NONE);
        Ok(())
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), CodecError> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), CodecError> {
        self.out.push(TAG_NONE);
        Ok(())
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<(), CodecError> {
        self.out.push(TAG_NONE);
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<(), CodecError> {
        self.serialize_str(variant)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<(), CodecError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), CodecError> {
        self.out.push(TAG_MAP_BEGIN);
        write_len_prefixed_bytes(self.out, TAG_STR, variant.as_bytes());
        value.serialize(Serializer { out: self.out })?;
        self.out.push(TAG_END);
        Ok(())
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<SeqSerializer<'a>, CodecError> {
        match len {
            Some(count) => {
                self.out.push(TAG_SEQ);
                write_var_u64(self.out, count as u64);
                Ok(SeqSerializer {
                    out: self.out,
                    terminated: false,
                })
            }
            None => {
                self.out.push(TAG_SEQ_BEGIN);
                Ok(SeqSerializer {
                    out: self.out,
                    terminated: true,
                })
            }
        }
    }

    fn serialize_tuple(self, len: usize) -> Result<SeqSerializer<'a>, CodecError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<SeqSerializer<'a>, CodecError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<TupleVariantSerializer<'a>, CodecError> {
        self.out.push(TAG_MAP_BEGIN);
        write_len_prefixed_bytes(self.out, TAG_STR, variant.as_bytes());
        self.out.push(TAG_SEQ);
        write_var_u64(self.out, len as u64);
        Ok(TupleVariantSerializer { out: self.out })
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<MapSerializer<'a>, CodecError> {
        self.out.push(TAG_MAP_BEGIN);
        Ok(MapSerializer {
            out: self.out,
            extra_end: false,
        })
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<MapSerializer<'a>, CodecError> {
        self.out.push(TAG_MAP_BEGIN);
        Ok(MapSerializer {
            out: self.out,
            extra_end: false,
        })
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<MapSerializer<'a>, CodecError> {
        self.out.push(TAG_MAP_BEGIN);
        write_len_prefixed_bytes(self.out, TAG_STR, variant.as_bytes());
        self.out.push(TAG_MAP_BEGIN);
        Ok(MapSerializer {
            out: self.out,
            extra_end: true,
        })
    }
}

struct Deserializer<'de> {
    bytes: &'de [u8],
    depth: u8,
}

impl<'de> Deserializer<'de> {
    fn new(bytes: &'de [u8]) -> Self {
        Self { bytes, depth: 0 }
    }

    fn enter(&mut self) -> Result<(), CodecError> {
        if self.depth >= MAX_DECODE_DEPTH {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn peek_u8(&self) -> Result<u8, CodecError> {
        self.bytes
            .first()
            .copied()
            .ok_or(CodecError(ProtocolErrorCode::InvalidPayload))
    }

    fn read_u8(&mut self) -> Result<u8, CodecError> {
        let Some((&first, tail)) = self.bytes.split_first() else {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        };
        self.bytes = tail;
        Ok(first)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'de [u8], CodecError> {
        if self.bytes.len() < len {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    fn read_var_u64(&mut self) -> Result<u64, CodecError> {
        let mut result = 0u64;
        let mut shift = 0u32;
        for index in 0..10 {
            let byte = self.read_u8()?;
            if index == 9 && (byte & 0xfe) != 0 {
                return Err(CodecError(ProtocolErrorCode::InvalidPayload));
            }
            result |= u64::from(byte & 0x7f) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(CodecError(ProtocolErrorCode::InvalidPayload))
    }

    fn read_len(&mut self) -> Result<usize, CodecError> {
        let len = self.read_var_u64()?;
        usize::try_from(len)
            .ok()
            .filter(|&n| n <= self.bytes.len())
            .ok_or(CodecError(ProtocolErrorCode::InvalidPayload))
    }

    fn read_nint(&mut self) -> Result<i64, CodecError> {
        let mag = self.read_var_u64()?;
        if mag > i64::MAX as u64 {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        Ok(!(mag as i64))
    }

    fn read_str_body(&mut self) -> Result<&'de str, CodecError> {
        let len = self.read_len()?;
        let slice = self.read_exact(len)?;
        std::str::from_utf8(slice).map_err(|_| CodecError(ProtocolErrorCode::InvalidPayload))
    }

    fn read_bytes_body(&mut self) -> Result<&'de [u8], CodecError> {
        let len = self.read_len()?;
        self.read_exact(len)
    }
}

struct CountedSeq<'a, 'de> {
    de: &'a mut Deserializer<'de>,
    remaining: usize,
}

impl<'de> SeqAccess<'de> for CountedSeq<'_, 'de> {
    type Error = CodecError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, CodecError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining.min(1024))
    }
}

struct DelimitedSeq<'a, 'de> {
    de: &'a mut Deserializer<'de>,
    ended: bool,
}

impl<'de> SeqAccess<'de> for DelimitedSeq<'_, 'de> {
    type Error = CodecError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, CodecError> {
        if self.ended {
            return Ok(None);
        }
        if self.de.peek_u8()? == TAG_END {
            self.de.read_u8()?;
            self.ended = true;
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }
}

struct DelimitedMap<'a, 'de> {
    de: &'a mut Deserializer<'de>,
    ended: bool,
}

impl<'de> MapAccess<'de> for DelimitedMap<'_, 'de> {
    type Error = CodecError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, CodecError> {
        if self.ended {
            return Ok(None);
        }
        if self.de.peek_u8()? == TAG_END {
            self.de.read_u8()?;
            self.ended = true;
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, CodecError> {
        seed.deserialize(&mut *self.de)
    }
}

struct UnitEnumAccess<'de> {
    variant: &'de str,
}

impl<'de> EnumAccess<'de> for UnitEnumAccess<'de> {
    type Error = CodecError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), CodecError> {
        let value = seed.deserialize(de::value::BorrowedStrDeserializer::<CodecError>::new(
            self.variant,
        ))?;
        Ok((value, self))
    }
}

impl<'de> VariantAccess<'de> for UnitEnumAccess<'de> {
    type Error = CodecError;

    fn unit_variant(self) -> Result<(), CodecError> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        _seed: T,
    ) -> Result<T::Value, CodecError> {
        Err(CodecError(ProtocolErrorCode::InvalidPayload))
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        _visitor: V,
    ) -> Result<V::Value, CodecError> {
        Err(CodecError(ProtocolErrorCode::InvalidPayload))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, CodecError> {
        Err(CodecError(ProtocolErrorCode::InvalidPayload))
    }
}

struct MapEnumAccess<'a, 'de> {
    de: &'a mut Deserializer<'de>,
}

impl<'de> EnumAccess<'de> for MapEnumAccess<'_, 'de> {
    type Error = CodecError;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), CodecError> {
        let value = seed.deserialize(&mut *self.de)?;
        Ok((value, self))
    }
}

impl<'de> VariantAccess<'de> for MapEnumAccess<'_, 'de> {
    type Error = CodecError;

    fn unit_variant(self) -> Result<(), CodecError> {
        if self.de.read_u8()? != TAG_NONE {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        if self.de.read_u8()? != TAG_END {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, CodecError> {
        let value = seed.deserialize(&mut *self.de)?;
        if self.de.read_u8()? != TAG_END {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        Ok(value)
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, CodecError> {
        let value = serde::Deserializer::deserialize_seq(&mut *self.de, visitor)?;
        if self.de.read_u8()? != TAG_END {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        Ok(value)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, CodecError> {
        let value = serde::Deserializer::deserialize_map(&mut *self.de, visitor)?;
        if self.de.read_u8()? != TAG_END {
            return Err(CodecError(ProtocolErrorCode::InvalidPayload));
        }
        Ok(value)
    }
}

impl<'de> serde::Deserializer<'de> for &mut Deserializer<'de> {
    type Error = CodecError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, CodecError> {
        match self.read_u8()? {
            TAG_NONE => visitor.visit_unit(),
            TAG_FALSE => visitor.visit_bool(false),
            TAG_TRUE => visitor.visit_bool(true),
            TAG_UINT => visitor.visit_u64(self.read_var_u64()?),
            TAG_NINT => visitor.visit_i64(self.read_nint()?),
            TAG_F32 => {
                let bytes = self.read_exact(4)?;
                visitor.visit_f32(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            }
            TAG_F64 => {
                let bytes = self.read_exact(8)?;
                visitor.visit_f64(f64::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]))
            }
            TAG_STR => visitor.visit_borrowed_str(self.read_str_body()?),
            TAG_BYTES => visitor.visit_borrowed_bytes(self.read_bytes_body()?),
            TAG_SEQ => {
                self.enter()?;
                let remaining = self.read_len()?;
                let result = visitor.visit_seq(CountedSeq {
                    de: self,
                    remaining,
                });
                self.leave();
                result
            }
            TAG_SEQ_BEGIN => {
                self.enter()?;
                let result = visitor.visit_seq(DelimitedSeq {
                    de: self,
                    ended: false,
                });
                self.leave();
                result
            }
            TAG_MAP_BEGIN => {
                self.enter()?;
                let result = visitor.visit_map(DelimitedMap {
                    de: self,
                    ended: false,
                });
                self.leave();
                result
            }
            _ => Err(CodecError(ProtocolErrorCode::InvalidPayload)),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, CodecError> {
        if self.peek_u8()? == TAG_NONE {
            self.read_u8()?;
            visitor.visit_none()
        } else {
            self.enter()?;
            let result = visitor.visit_some(&mut *self);
            self.leave();
            result
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, CodecError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, CodecError> {
        match self.peek_u8()? {
            TAG_STR => {
                self.read_u8()?;
                let variant = self.read_str_body()?;
                visitor.visit_enum(UnitEnumAccess { variant })
            }
            TAG_MAP_BEGIN => {
                self.read_u8()?;
                self.enter()?;
                let result = visitor.visit_enum(MapEnumAccess { de: self });
                self.leave();
                result
            }
            _ => Err(CodecError(ProtocolErrorCode::InvalidPayload)),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
        identifier ignored_any
    }
}

fn encode_framed_into(
    out: &mut Vec<u8>,
    write_body: impl FnOnce(&mut Vec<u8>) -> Result<(), ProtocolErrorCode>,
) -> Result<(), ProtocolErrorCode> {
    let start = out.len();
    out.extend_from_slice(&[0u8; FRAME_HEADER_BYTES]);
    if let Err(error) = write_body(out) {
        out.truncate(start);
        return Err(error);
    }
    let payload_len = out.len() - start - FRAME_HEADER_BYTES;
    if payload_len == 0 || payload_len > MAX_REQUEST_BYTES {
        out.truncate(start);
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let Ok(length) = u32::try_from(payload_len) else {
        out.truncate(start);
        return Err(ProtocolErrorCode::RequestTooLarge);
    };
    out[start..start + FRAME_HEADER_BYTES].copy_from_slice(&length.to_be_bytes());
    Ok(())
}

fn serialize_into<T: Serialize + ?Sized>(
    value: &T,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    value.serialize(Serializer { out }).map_err(|error| error.0)
}

fn deserialize_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ProtocolErrorCode> {
    if bytes.is_empty() {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let mut deserializer = Deserializer::new(bytes);
    let value = T::deserialize(&mut deserializer).map_err(|error| error.0)?;
    if !deserializer.bytes.is_empty() {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    Ok(value)
}

#[derive(Serialize)]
struct BorrowedSessionView<'a> {
    composing: bool,
    #[serde(skip_serializing_if = "str::is_empty")]
    preedit: &'a str,
    #[serde(skip_serializing_if = "is_zero_u32")]
    cursor_utf16: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<&'a str>,
    end_composition: bool,
    teardown_policy: crate::engine::TeardownPolicy,
    candidates_selectable: bool,
    generation: u64,
    candidate_update: CandidateUpdateKind,
    #[serde(skip_serializing_if = "<[CandidateItem]>::is_empty")]
    candidates: &'a [CandidateItem],
}

impl<'a> BorrowedSessionView<'a> {
    fn from_parts(
        view: &'a SessionView,
        candidate_update: CandidateUpdateKind,
        candidates: &'a [CandidateItem],
    ) -> Self {
        let SessionView {
            composing,
            preedit,
            cursor_utf16,
            commit,
            end_composition,
            teardown_policy,
            candidates_selectable,
            generation,
            candidate_update: _,
            candidates: _,
        } = view;
        Self {
            composing: *composing,
            preedit: preedit.as_str(),
            cursor_utf16: *cursor_utf16,
            commit: commit.as_deref(),
            end_composition: *end_composition,
            teardown_policy: *teardown_policy,
            candidates_selectable: *candidates_selectable,
            generation: *generation,
            candidate_update,
            candidates,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
enum BorrowedEngineResponse<'a> {
    CandidatePreview(BorrowedSessionView<'a>),
    Update(BorrowedSessionView<'a>),
}

struct ChainedCandidates<'a> {
    base: &'a [CandidateItem],
    extra: &'a [&'a [CandidateItem]],
}

impl Serialize for ChainedCandidates<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let total = self.base.len() + self.extra.iter().map(|chunk| chunk.len()).sum::<usize>();
        let mut seq = serializer.serialize_seq(Some(total))?;
        for item in self.base {
            seq.serialize_element(item)?;
        }
        for chunk in self.extra {
            for item in *chunk {
                seq.serialize_element(item)?;
            }
        }
        seq.end()
    }
}

#[derive(Serialize)]
struct BorrowedCandidateSnapshot<'a> {
    revision: u64,
    generation: u64,
    selected_id: Option<u32>,
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
    candidates: ChainedCandidates<'a>,
}

impl<'a> From<&'a CandidateSnapshotRef<'a>> for BorrowedCandidateSnapshot<'a> {
    fn from(snapshot: &'a CandidateSnapshotRef<'a>) -> Self {
        let CandidateSnapshot {
            revision: _,
            generation: _,
            selected_id: _,
            visible: _,
            selectable: _,
            anchor: _,
            candidates: _,
        } = &CandidateSnapshot::default();
        Self {
            revision: snapshot.revision,
            generation: snapshot.generation,
            selected_id: snapshot.selected_id,
            visible: snapshot.visible,
            selectable: snapshot.selectable,
            anchor: snapshot.anchor,
            candidates: ChainedCandidates {
                base: snapshot.base_candidates,
                extra: snapshot.extra_chunks,
            },
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum BorrowedUiClientMessage<'a> {
    Snapshot(BorrowedCandidateSnapshot<'a>),
    Append { candidates: &'a [CandidateItem] },
    State(&'a CandidateStateUpdate),
    Intent(&'a CandidateIntent),
}

pub(crate) fn decode_engine_request_envelope_bytes(
    bytes: &[u8],
) -> Result<EngineRequestEnvelope, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let mut decoder = Deserializer::new(bytes);
    let request_id = decoder.read_var_u64()?;
    let request = EngineRequest::deserialize(&mut decoder).map_err(|error| error.0)?;
    if !decoder.bytes.is_empty() {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    Ok(EngineRequestEnvelope {
        request_id,
        request,
    })
}

pub(crate) fn decode_engine_response_envelope_bytes(
    bytes: &[u8],
) -> Result<EngineResponseEnvelope, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let mut decoder = Deserializer::new(bytes);
    let request_id = decoder.read_var_u64()?;
    let response = EngineResponse::deserialize(&mut decoder).map_err(|error| error.0)?;
    if !decoder.bytes.is_empty() {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    Ok(EngineResponseEnvelope {
        request_id,
        response,
    })
}

/// Appends one length-prefixed multiplexed engine request frame into `out`.
pub fn encode_framed_engine_request_into(
    request_id: u64,
    request: &EngineRequest,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        write_var_u64(buf, request_id);
        serialize_into(request, buf)
    })
}

/// Appends one length-prefixed multiplexed engine response frame into `out`.
pub fn encode_framed_engine_response_into(
    request_id: u64,
    response: &EngineResponse,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        write_var_u64(buf, request_id);
        serialize_into(response, buf)
    })
}

/// Appends a length-prefixed `CandidatePreview` response frame from a borrowed slice.
pub fn encode_framed_candidate_preview_into(
    request_id: u64,
    view: &SessionView,
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        write_var_u64(buf, request_id);
        let msg = BorrowedEngineResponse::CandidatePreview(BorrowedSessionView::from_parts(
            view,
            CandidateUpdateKind::Replace,
            candidates,
        ));
        serialize_into(&msg, buf)
    })
}

/// Appends a length-prefixed `Update(Append)` response frame from a borrowed slice.
pub fn encode_framed_candidate_append_into(
    request_id: u64,
    view: &SessionView,
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        write_var_u64(buf, request_id);
        let msg = BorrowedEngineResponse::Update(BorrowedSessionView::from_parts(
            view,
            CandidateUpdateKind::Append,
            candidates,
        ));
        serialize_into(&msg, buf)
    })
}

pub(crate) fn decode_ui_client_bytes(bytes: &[u8]) -> Result<UiClientMessage, ProtocolErrorCode> {
    deserialize_slice(bytes)
}

pub(crate) fn decode_ui_server_bytes(bytes: &[u8]) -> Result<UiServerMessage, ProtocolErrorCode> {
    deserialize_slice(bytes)
}

/// Appends one length-prefixed `UiClientMessage` frame into `out`.
pub fn encode_framed_ui_client_into(
    message: &UiClientMessage,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| serialize_into(message, buf))
}

/// Appends one length-prefixed `UiClientMessage::Snapshot` frame from borrowed candidate slices.
pub fn encode_framed_ui_snapshot_into(
    snapshot: &CandidateSnapshotRef<'_>,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        let msg = BorrowedUiClientMessage::Snapshot(BorrowedCandidateSnapshot::from(snapshot));
        serialize_into(&msg, buf)
    })
}

/// Appends one length-prefixed `UiClientMessage::Append` frame from a borrowed slice.
pub fn encode_framed_ui_append_into(
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        serialize_into(&BorrowedUiClientMessage::Append { candidates }, buf)
    })
}

/// Appends one length-prefixed `UiClientMessage::State` frame into `out`.
pub fn encode_framed_ui_state_into(
    state: &CandidateStateUpdate,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        serialize_into(&BorrowedUiClientMessage::State(state), buf)
    })
}

/// Appends one length-prefixed `UiClientMessage::Intent` frame into `out`.
pub fn encode_framed_ui_intent_into(
    intent: &CandidateIntent,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        serialize_into(&BorrowedUiClientMessage::Intent(intent), buf)
    })
}

/// Appends one length-prefixed `UiServerMessage` frame into `out`.
pub fn encode_framed_ui_server_into(
    message: &UiServerMessage,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| serialize_into(message, buf))
}

#[cfg(test)]
pub(crate) fn encode_payload_bytes<T: Serialize + ?Sized>(
    value: &T,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    let mut payload = Vec::with_capacity(128);
    serialize_into(value, &mut payload)?;
    if payload.is_empty() || payload.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(payload)
}

#[cfg(test)]
pub(crate) fn decode_payload_bytes<T: DeserializeOwned>(
    bytes: &[u8],
) -> Result<T, ProtocolErrorCode> {
    deserialize_slice(bytes)
}

#[cfg(test)]
pub(crate) fn encode_engine_request_envelope_bytes(
    envelope: &EngineRequestEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    let mut payload = Vec::with_capacity(128);
    write_var_u64(&mut payload, envelope.request_id);
    serialize_into(&envelope.request, &mut payload)?;
    if payload.is_empty() || payload.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(payload)
}

#[cfg(test)]
pub(crate) fn encode_engine_response_envelope_bytes(
    envelope: &EngineResponseEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    let mut payload = Vec::with_capacity(128);
    write_var_u64(&mut payload, envelope.request_id);
    serialize_into(&envelope.response, &mut payload)?;
    if payload.is_empty() || payload.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(payload)
}
