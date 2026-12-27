//! Table schema, SQL values and their binary forms.
//!
//! # Catalog (page 0, `[36..4096]`, little-endian)
//! ```text
//! [36..40]  magic        b"GCAT"
//! [40..42]  version      u16 (1)
//! [42..44]  payload_len  u16
//! [44..]    payload, then zeros up to 4096
//!
//! payload: name_len u16, name, column_count u16,
//!          (name_len u16, name, type u8, flags u8) * column_count
//! ```
//! All zeros at `[36..40]` means there is no table. `flags` bit 0 marks the
//! primary key; types are `1 = INT`, `2 = TEXT`, `3 = BOOL`.
//!
//! # Rows
//! The primary key is the B+Tree key, so a leaf value holds only the other
//! columns, in schema order, each as a type tag followed by `i64`, `u16` length
//! plus UTF-8 bytes, or one byte.

use serde::{Deserialize, Serialize};

use crate::btree::MAX_VALUE_LEN;
use crate::error::{GlassError, Result};
use crate::storage::{PageData, PAGE_SIZE};

/// First byte of the catalog in page 0.
pub const CATALOG_OFFSET: usize = 36;
/// Largest catalog, prefix included.
pub const MAX_CATALOG_SIZE: usize = PAGE_SIZE - CATALOG_OFFSET;

const CATALOG_MAGIC: &[u8; 4] = b"GCAT";
const CATALOG_VERSION: u16 = 1;
/// Magic, version and payload length.
const PREFIX_SIZE: usize = 8;
const FLAG_PRIMARY_KEY: u8 = 1;

/// Type of a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColumnType {
    /// Signed 64-bit integer.
    Int,
    /// UTF-8 string.
    Text,
    /// Boolean.
    Bool,
}

impl ColumnType {
    /// The SQL spelling.
    pub fn sql_name(self) -> &'static str {
        match self {
            Self::Int => "INT",
            Self::Text => "TEXT",
            Self::Bool => "BOOL",
        }
    }

    fn tag(self) -> u8 {
        match self {
            Self::Int => 1,
            Self::Text => 2,
            Self::Bool => 3,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::Int),
            2 => Some(Self::Text),
            3 => Some(Self::Bool),
            _ => None,
        }
    }
}

/// A SQL value. Serializes as the bare JSON number, string or boolean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SqlValue {
    /// An `INT`.
    Int(i64),
    /// A `TEXT`.
    Text(String),
    /// A `BOOL`.
    Bool(bool),
}

/// Short name for [`SqlValue`].
pub type Value = SqlValue;

impl SqlValue {
    /// The column type this value belongs to.
    pub fn column_type(&self) -> ColumnType {
        match self {
            Self::Int(_) => ColumnType::Int,
            Self::Text(_) => ColumnType::Text,
            Self::Bool(_) => ColumnType::Bool,
        }
    }
}

impl std::fmt::Display for SqlValue {
    /// The SQL literal.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Int(value) => write!(f, "{value}"),
            Self::Text(value) => write!(f, "'{}'", value.replace('\'', "''")),
            Self::Bool(true) => f.write_str("TRUE"),
            Self::Bool(false) => f.write_str("FALSE"),
        }
    }
}

/// One column of a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDef {
    /// Name, matched ignoring ASCII case.
    pub name: String,
    /// Type.
    pub col_type: ColumnType,
    /// Whether it is the B+Tree key.
    pub is_primary_key: bool,
}

/// The definition of a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSchema {
    /// Table name, matched ignoring ASCII case.
    pub name: String,
    /// Columns in declaration order.
    pub columns: Vec<ColumnDef>,
}

fn corrupt(what: &str) -> GlassError {
    GlassError::CorruptPage(format!("catalog: {what}"))
}

/// Bounds-checked sequential reader over catalog and row bytes.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.bytes.len() {
            return Err(corrupt("content ends early"));
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    fn u8(&mut self) -> Result<u8> {
        self.array::<1>().map(|[byte]| byte)
    }

    fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn string(&mut self) -> Result<String> {
        let len = usize::from(self.u16()?);
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| corrupt("string is not UTF-8"))
    }
}

/// Appends a `u16` length and the bytes. Callers bound the total size, so a
/// length that does not fit is rejected afterwards.
fn put_string(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u16).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

impl TableSchema {
    /// Checks that the table can be stored and used: distinct column names,
    /// exactly one `INT PRIMARY KEY`, and a catalog that fits in page 0.
    pub fn validate(&self) -> Result<()> {
        let invalid = |message: String| Err(GlassError::InvalidSchema(message));
        if self.name.is_empty() || self.columns.is_empty() {
            return invalid("a table needs a name and at least one column".to_owned());
        }
        for (index, column) in self.columns.iter().enumerate() {
            if column.name.is_empty() {
                return invalid("column names cannot be empty".to_owned());
            }
            if self.columns[..index]
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case(&column.name))
            {
                return invalid(format!("duplicate column '{}'", column.name));
            }
        }
        let keys: Vec<&ColumnDef> = self.columns.iter().filter(|c| c.is_primary_key).collect();
        match keys.as_slice() {
            [key] if key.col_type == ColumnType::Int => {}
            [key] => {
                return invalid(format!(
                    "primary key '{}' must be INT, not {}",
                    key.name,
                    key.col_type.sql_name()
                ))
            }
            _ => {
                return invalid(format!(
                    "a table needs exactly one INT PRIMARY KEY column, found {}",
                    keys.len()
                ))
            }
        }
        let size = self.encoded_len();
        if size > MAX_CATALOG_SIZE {
            return Err(GlassError::CatalogTooLarge {
                size,
                max: MAX_CATALOG_SIZE,
            });
        }
        Ok(())
    }

    /// Position of the primary key column.
    pub fn primary_key_index(&self) -> Result<usize> {
        self.columns
            .iter()
            .position(|c| c.is_primary_key)
            .ok_or_else(|| {
                GlassError::InvalidSchema(format!("table '{}' has no primary key", self.name))
            })
    }

    /// Position of the column called `name`.
    pub fn column_index(&self, name: &str) -> Result<usize> {
        self.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| GlassError::ColumnNotFound {
                table: self.name.clone(),
                column: name.to_owned(),
            })
    }

    /// Bytes the catalog occupies in page 0, prefix included.
    pub fn encoded_len(&self) -> usize {
        let columns: usize = self.columns.iter().map(|c| 2 + c.name.len() + 2).sum();
        PREFIX_SIZE + 2 + self.name.len() + 2 + columns
    }

    /// Writes the catalog into `[36..4096]` of page 0, zeroing what is left.
    pub(crate) fn encode_into(&self, page: &mut PageData) -> Result<()> {
        let size = self.encoded_len();
        if size > MAX_CATALOG_SIZE {
            return Err(GlassError::CatalogTooLarge {
                size,
                max: MAX_CATALOG_SIZE,
            });
        }
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(CATALOG_MAGIC);
        bytes.extend_from_slice(&CATALOG_VERSION.to_le_bytes());
        bytes.extend_from_slice(&((size - PREFIX_SIZE) as u16).to_le_bytes());
        put_string(&mut bytes, &self.name);
        bytes.extend_from_slice(&(self.columns.len() as u16).to_le_bytes());
        for column in &self.columns {
            put_string(&mut bytes, &column.name);
            let flags = if column.is_primary_key {
                FLAG_PRIMARY_KEY
            } else {
                0
            };
            bytes.extend_from_slice(&[column.col_type.tag(), flags]);
        }
        let area = &mut page[CATALOG_OFFSET..];
        area.fill(0);
        area[..bytes.len()].copy_from_slice(&bytes);
        Ok(())
    }

    /// Reads the catalog of page 0, `None` if it holds no table.
    pub fn decode_from(page: &PageData) -> Result<Option<Self>> {
        let mut reader = Reader {
            bytes: &page[CATALOG_OFFSET..],
        };
        let magic = reader.array::<4>()?;
        if magic == [0; 4] {
            return Ok(None);
        }
        if &magic != CATALOG_MAGIC {
            return Err(corrupt("invalid magic"));
        }
        if reader.u16()? != CATALOG_VERSION {
            return Err(corrupt("unsupported version"));
        }
        let len = usize::from(reader.u16()?);
        let mut reader = Reader {
            bytes: reader.take(len)?,
        };
        let name = reader.string()?;
        let mut columns = Vec::new();
        for _ in 0..reader.u16()? {
            let name = reader.string()?;
            let col_type =
                ColumnType::from_tag(reader.u8()?).ok_or_else(|| corrupt("unknown type"))?;
            let is_primary_key = reader.u8()? & FLAG_PRIMARY_KEY != 0;
            columns.push(ColumnDef {
                name,
                col_type,
                is_primary_key,
            });
        }
        let schema = Self { name, columns };
        schema
            .validate()
            .map_err(|error| corrupt(&error.to_string()))?;
        Ok(Some(schema))
    }

    /// Splits a row, given in schema order with matching types, into its
    /// B+Tree key and leaf value.
    pub fn encode_row(&self, row: &[SqlValue]) -> Result<(i64, Vec<u8>)> {
        if row.len() != self.columns.len() {
            return Err(GlassError::ColumnCountMismatch {
                expected: self.columns.len(),
                found: row.len(),
            });
        }
        let mut key = None;
        let mut bytes = Vec::new();
        for (column, value) in self.columns.iter().zip(row) {
            if value.column_type() != column.col_type {
                return Err(GlassError::TypeMismatch {
                    column: column.name.clone(),
                    expected: column.col_type.sql_name(),
                    found: value.column_type().sql_name(),
                });
            }
            match value {
                SqlValue::Int(number) if column.is_primary_key => key = Some(*number),
                SqlValue::Int(number) => {
                    bytes.push(column.col_type.tag());
                    bytes.extend_from_slice(&number.to_le_bytes());
                }
                SqlValue::Text(text) => {
                    bytes.push(column.col_type.tag());
                    put_string(&mut bytes, text);
                }
                SqlValue::Bool(flag) => {
                    bytes.extend_from_slice(&[column.col_type.tag(), u8::from(*flag)]);
                }
            }
        }
        if bytes.len() > MAX_VALUE_LEN {
            return Err(GlassError::EntryTooLarge {
                len: bytes.len(),
                max: MAX_VALUE_LEN,
            });
        }
        let key = key.ok_or_else(|| {
            GlassError::InvalidSchema(format!("table '{}' has no primary key", self.name))
        })?;
        Ok((key, bytes))
    }

    /// Rebuilds a row, in schema order, from a leaf entry.
    pub fn decode_row(&self, key: i64, value: &[u8]) -> Result<Vec<SqlValue>> {
        let bad_row =
            || GlassError::CorruptPage(format!("row {key} does not match the table schema"));
        let mut reader = Reader { bytes: value };
        let mut row = Vec::with_capacity(self.columns.len());
        for column in &self.columns {
            if column.is_primary_key {
                row.push(SqlValue::Int(key));
                continue;
            }
            if reader.u8().map_err(|_| bad_row())? != column.col_type.tag() {
                return Err(bad_row());
            }
            row.push(match column.col_type {
                ColumnType::Int => {
                    SqlValue::Int(i64::from_le_bytes(reader.array().map_err(|_| bad_row())?))
                }
                ColumnType::Text => SqlValue::Text(reader.string().map_err(|_| bad_row())?),
                ColumnType::Bool => SqlValue::Bool(match reader.u8().map_err(|_| bad_row())? {
                    0 => false,
                    1 => true,
                    _ => return Err(bad_row()),
                }),
            });
        }
        if reader.bytes.is_empty() {
            Ok(row)
        } else {
            Err(bad_row())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, col_type: ColumnType, is_primary_key: bool) -> ColumnDef {
        ColumnDef {
            name: name.to_owned(),
            col_type,
            is_primary_key,
        }
    }

    fn schema() -> TableSchema {
        TableSchema {
            name: "t".to_owned(),
            columns: vec![
                column("name", ColumnType::Text, false),
                column("id", ColumnType::Int, true),
                column("ok", ColumnType::Bool, false),
                column("n", ColumnType::Int, false),
            ],
        }
    }

    #[test]
    fn catalog_has_exact_layout_and_round_trips() {
        let mut page = [0xEE; PAGE_SIZE];
        schema().encode_into(&mut page).unwrap();
        let end = CATALOG_OFFSET + schema().encoded_len();
        assert_eq!(&page[36..40], b"GCAT");
        assert_eq!(page[40..42], [1, 0]);
        assert_eq!(
            usize::from(u16::from_le_bytes([page[42], page[43]])),
            end - 44
        );
        assert_eq!(page[44..47], [1, 0, b't']);
        assert_eq!(page[47..49], [4, 0]);
        assert!(page[end..].iter().all(|&b| b == 0));
        assert!(page[..36].iter().all(|&b| b == 0xEE));
        assert_eq!(TableSchema::decode_from(&page).unwrap(), Some(schema()));
    }

    #[test]
    fn empty_area_is_no_table_and_garbage_is_an_error() {
        let mut page = [0; PAGE_SIZE];
        assert_eq!(TableSchema::decode_from(&page).unwrap(), None);
        page[36] = 0xAB;
        assert!(TableSchema::decode_from(&page).is_err());
        schema().encode_into(&mut page).unwrap();
        page[42..44].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(TableSchema::decode_from(&page).is_err());
    }

    #[test]
    fn rows_round_trip_and_reject_damage() {
        let row = vec![
            SqlValue::Text("é'x".to_owned()),
            SqlValue::Int(-7),
            SqlValue::Bool(true),
            SqlValue::Int(i64::MIN),
        ];
        let (key, bytes) = schema().encode_row(&row).unwrap();
        assert_eq!(key, -7);
        assert_eq!(schema().decode_row(key, &bytes).unwrap(), row);
        assert!(schema().decode_row(key, &bytes[..bytes.len() - 1]).is_err());
        assert!(schema().decode_row(key, b"raw bytes").is_err());
    }

    #[test]
    fn oversized_catalog_is_rejected() {
        let mut big = schema();
        big.columns[0].name = "x".repeat(MAX_CATALOG_SIZE);
        assert!(matches!(
            big.validate(),
            Err(GlassError::CatalogTooLarge { .. })
        ));
    }

    #[test]
    fn values_serialize_as_bare_json() {
        let row = vec![
            SqlValue::Int(1),
            SqlValue::Text("a".to_owned()),
            SqlValue::Bool(false),
        ];
        let json = serde_json::to_string(&row).unwrap();
        assert_eq!(json, r#"[1,"a",false]"#);
        assert_eq!(serde_json::from_str::<Vec<SqlValue>>(&json).unwrap(), row);
    }
}
