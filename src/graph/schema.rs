use crate::pack::Payload;
use crate::Result;
use parquet::file::metadata::ParquetMetaDataReader;
use serde::{
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, io,
    io::Read,
};

pub(super) const PREFIX_BYTES: usize = 64 << 10;
const FOOTER_BYTES: usize = 256 << 10;
const MAX_ROWS: usize = 32;
const MAX_COLUMNS: usize = 64;
const MAX_NAME: usize = 128;
const MAX_PARQUET_NODES: u32 = 128;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Format {
    Csv,
    Json,
    Parquet,
}

impl Format {
    pub fn for_path(path: &str) -> Option<Self> {
        let (_, extension) = path.rsplit_once('.')?;
        match extension.to_ascii_lowercase().as_str() {
            "csv" => Some(Self::Csv),
            "json" => Some(Self::Json),
            "parquet" => Some(Self::Parquet),
            _ => None,
        }
    }

    pub fn cache_identity(self) -> (&'static str, &'static str) {
        match self {
            Self::Csv => ("schema/2", "csv_schema"),
            Self::Json => ("schema/2", "json_schema"),
            Self::Parquet => ("schema/1", "parquet_schema"),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Schema {
    format: Format,
    status: Status,
    sampled_rows: usize,
    truncated: bool,
    fields: Vec<Field>,
}

#[derive(Serialize, Deserialize)]
struct Field {
    path: Vec<String>,
    types: BTreeSet<String>,
    observed_nullable: Option<bool>,
    logical_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    definition_level: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repetition_level: Option<i16>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Sampled,
    Partial,
    Declared,
    Invalid,
    Unsupported,
    LimitExceeded,
}

impl Schema {
    pub(super) fn missing_csv_key_fields<'a>(&self, key: &'a [String]) -> Vec<&'a str> {
        if !matches!((self.format, self.status), (Format::Csv, Status::Sampled)) {
            return Vec::new();
        }
        key.iter()
            .filter(|name| {
                !self
                    .fields
                    .iter()
                    .any(|field| field.path == [name.as_str()])
            })
            .map(String::as_str)
            .collect()
    }

    fn new(format: Format, status: Status) -> Self {
        Self {
            format,
            status,
            sampled_rows: 0,
            truncated: false,
            fields: Vec::new(),
        }
    }
}

pub(super) fn probe(format: Format, blob: &Payload<'_>) -> Result<Schema> {
    if let Format::Parquet = format {
        return parquet(blob);
    }
    let size = blob.len();
    let mut bytes = vec![0; size.min(PREFIX_BYTES)];
    blob.read_at_exact(&mut bytes, 0)?;
    let clipped = size > bytes.len();
    Ok(match format {
        Format::Csv => csv(&bytes, clipped),
        Format::Json => json(&bytes, clipped),
        Format::Parquet => unreachable!(),
    })
}

fn field(name: String) -> Field {
    Field {
        path: vec![name],
        types: BTreeSet::new(),
        observed_nullable: Some(false),
        logical_type: None,
        definition_level: None,
        repetition_level: None,
    }
}

struct CsvPrefix<'a> {
    bytes: &'a [u8],
    clipped: bool,
}

impl Read for CsvPrefix<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // At the sampling boundary, CSV must not use EOF to finish a record.
        if self.clipped && self.bytes.is_empty() && !buffer.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.bytes.read(buffer)
    }
}

fn csv_prefix_ended(error: &csv::Error) -> bool {
    matches!(error.kind(), csv::ErrorKind::Io(error) if error.kind() == io::ErrorKind::UnexpectedEof)
}

fn csv(bytes: &[u8], clipped: bool) -> Schema {
    let mut schema = Schema::new(Format::Csv, Status::Sampled);
    schema.truncated = clipped;
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(CsvPrefix { bytes, clipped });
    let headers = match reader.headers() {
        Ok(headers) => headers.clone(),
        Err(error) => {
            schema.status = if csv_prefix_ended(&error) {
                Status::LimitExceeded
            } else {
                Status::Invalid
            };
            return schema;
        }
    };
    let mut seen = BTreeSet::new();
    for (index, name) in headers.iter().enumerate() {
        if name.is_empty() || !seen.insert(name) {
            schema.status = Status::Partial;
        }
        if index == MAX_COLUMNS || name.len() > MAX_NAME {
            schema.status = Status::Partial;
            schema.truncated = true;
            break;
        }
        schema.fields.push(field(name.to_owned()));
    }
    if headers.is_empty() {
        schema.status = Status::Invalid;
        return schema;
    }
    let mut bytes = csv::ByteRecord::new();
    loop {
        match reader.read_byte_record(&mut bytes) {
            Ok(false) => break,
            Ok(true) => {}
            Err(error) if csv_prefix_ended(&error) => break,
            Err(_) => {
                schema.status = Status::Partial;
                break;
            }
        }
        if schema.sampled_rows == MAX_ROWS {
            schema.truncated = true;
            break;
        }
        let Ok(record) = csv::StringRecord::from_byte_record(std::mem::take(&mut bytes)) else {
            schema.status = Status::Partial;
            break;
        };
        if record.len() != headers.len() {
            schema.status = Status::Partial;
        }
        schema.sampled_rows += 1;
        for (index, field) in schema.fields.iter_mut().enumerate() {
            match record.get(index).filter(|value| !value.is_empty()) {
                Some("true" | "false") => {
                    field.types.insert("boolean".into());
                }
                Some(value) if value.parse::<i64>().is_ok() => {
                    field.types.insert("integer".into());
                }
                Some(value) if value.parse::<f64>().is_ok_and(f64::is_finite) => {
                    field.types.insert("number".into());
                }
                Some(_) => {
                    field.types.insert("string".into());
                }
                None => field.observed_nullable = Some(true),
            }
        }
        bytes = record.into_byte_record();
    }
    schema
}

#[derive(Default)]
struct JsonSample {
    rows: usize,
    invalid_rows: bool,
    row_limit: bool,
    truncated: bool,
    fields: BTreeMap<String, (Field, usize)>,
}

impl JsonSample {
    fn row(&mut self, row: serde_json::Map<String, Value>) {
        self.rows += 1;
        for (name, value) in row {
            if name.len() > MAX_NAME
                || (!self.fields.contains_key(&name) && self.fields.len() == MAX_COLUMNS)
            {
                self.truncated = true;
                continue;
            }
            let (field, seen) = self
                .fields
                .entry(name.clone())
                .or_insert_with(|| (field(name), 0));
            *seen += 1;
            let kind = match value {
                Value::Null => {
                    field.observed_nullable = Some(true);
                    continue;
                }
                Value::Bool(_) => "boolean",
                Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            };
            field.types.insert(kind.into());
        }
    }
}

impl<'de> Visitor<'de> for &mut JsonSample {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object or an array of objects")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<(), A::Error> {
        let row = serde_json::Map::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
        self.row(row);
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> std::result::Result<(), A::Error> {
        while self.rows < MAX_ROWS {
            match sequence.next_element()? {
                Some(Value::Object(row)) => self.row(row),
                Some(_) => {
                    self.rows += 1;
                    self.invalid_rows = true;
                }
                None => return Ok(()),
            }
        }
        sequence.next_element_seed(OmittedRow(&mut self.row_limit))?;
        Ok(())
    }
}

struct OmittedRow<'a>(&'a mut bool);

impl<'de> DeserializeSeed<'de> for OmittedRow<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> std::result::Result<(), D::Error> {
        // SeqAccess calls the seed only when it finds another element.
        *self.0 = true;
        Err(de::Error::custom("schema sample excludes further rows"))
    }
}

fn json(bytes: &[u8], clipped: bool) -> Schema {
    let mut sample = JsonSample::default();
    let mut reader = serde_json::Deserializer::from_slice(bytes);
    let result = reader
        .deserialize_any(&mut sample)
        .and_then(|()| reader.end());
    let status = match result {
        _ if sample.invalid_rows => Status::Partial,
        Ok(()) => Status::Sampled,
        Err(_) if sample.row_limit => Status::Sampled,
        Err(error) if clipped && error.is_eof() && sample.rows == 0 => Status::LimitExceeded,
        Err(error) if clipped && error.is_eof() => Status::Sampled,
        Err(_) if sample.rows > 0 => Status::Partial,
        Err(_) => Status::Invalid,
    };
    let mut schema = Schema::new(Format::Json, status);
    schema.sampled_rows = sample.rows;
    schema.truncated = clipped || sample.truncated || sample.row_limit;
    schema.fields = sample
        .fields
        .into_values()
        .map(|(mut field, seen)| {
            if seen < sample.rows {
                field.observed_nullable = Some(true);
            }
            field
        })
        .collect();
    schema
}

fn parquet(blob: &Payload<'_>) -> Result<Schema> {
    let mut schema = Schema::new(Format::Parquet, Status::Invalid);
    if blob.len() < 12 {
        return Ok(schema);
    }
    let mut magic = [0; 4];
    let mut trailer = [0; 8];
    blob.read_at_exact(&mut magic, 0)?;
    blob.read_at_exact(&mut trailer, blob.len() - 8)?;
    if &magic != b"PAR1" || &trailer[4..] != b"PAR1" {
        return Ok(schema);
    }
    let length = u32::from_le_bytes(trailer[..4].try_into().expect("4 bytes")) as usize;
    if length > blob.len() - 12 {
        return Ok(schema);
    }
    if length > FOOTER_BYTES {
        schema.status = Status::LimitExceeded;
        return Ok(schema);
    }
    let mut bytes = vec![0; length];
    blob.read_at_exact(&mut bytes, blob.len() - 8 - length)?;
    let Some(nodes) = schema_nodes(&bytes) else {
        schema.status = Status::Unsupported;
        return Ok(schema);
    };
    if nodes > MAX_PARQUET_NODES {
        schema.status = Status::LimitExceeded;
        return Ok(schema);
    }
    let Ok(declared) = ParquetMetaDataReader::decode_schema(&bytes) else {
        return Ok(schema);
    };
    schema.status = Status::Declared;
    for column in declared.columns() {
        let parts = column.path().parts();
        if schema.fields.len() == MAX_COLUMNS
            || parts.len() > 16
            || parts.iter().any(|name| name.len() > MAX_NAME)
        {
            schema.truncated = true;
            continue;
        }
        schema.fields.push(Field {
            path: parts.to_vec(),
            types: BTreeSet::from([format!("{:?}", column.physical_type())]),
            observed_nullable: None,
            logical_type: column.logical_type_ref().map(|kind| format!("{kind:?}")),
            definition_level: Some(column.max_def_level()),
            repetition_level: Some(column.max_rep_level()),
        });
    }
    Ok(schema)
}

fn schema_nodes(bytes: &[u8]) -> Option<u32> {
    // Canonical compact Thrift fields: version (I32), then schema (LIST of STRUCT).
    // Bound the number of elements before the decoder recursively builds the tree.
    let [0x15, 0x02 | 0x04, 0x19, list, tail @ ..] = bytes else {
        return None;
    };
    if list & 0x0f != 0x0c {
        return None;
    }
    let count = u32::from(list >> 4);
    if count < 15 {
        return Some(count);
    }
    let mut count = 0;
    for (shift, byte) in (0..28).step_by(7).zip(tail) {
        count |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(count);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn observed(schema: Schema) -> Value {
        let result = serde_json::to_value(schema).unwrap();
        json!({
            "rows": result["sampled_rows"],
            "types": result["fields"][0]["types"],
            "status": result["status"],
            "truncated": result["truncated"],
        })
    }

    #[test]
    fn json_sample_distinguishes_a_complete_array_from_omitted_rows() {
        for count in [31, 32, 33] {
            let rows = vec![json!({"v": 1}); count];
            let bytes = serde_json::to_vec(&rows).unwrap();
            assert_eq!(
                observed(json(&bytes, false)),
                json!({"rows": count.min(32), "types": ["integer"], "status": "sampled", "truncated": count > 32}),
                "array length {count}"
            );
        }
    }

    #[test]
    fn csv_ignores_invalid_utf8_beyond_the_row_limit() {
        let mut bytes = b"v\r\n\"1\"\r\n".to_vec();
        bytes.extend(b"1\r\n".repeat(31));
        bytes.extend_from_slice(b"\"omitted\r\n\xff\"\r\n");
        assert_eq!(
            observed(csv(&bytes, false)),
            json!({"rows": 32, "types": ["integer"], "status": "sampled", "truncated": true})
        );
    }

    #[test]
    fn csv_includes_a_record_ending_exactly_at_the_byte_limit() {
        for (opening, ending) in [
            (&b""[..], &b"\n"[..]),
            (&b"\"first\n\"\""[..], &b"\"\r\n"[..]),
        ] {
            let mut bytes = b"v\n".to_vec();
            bytes.extend_from_slice(opening);
            bytes.resize(PREFIX_BYTES - ending.len(), b'x');
            bytes.extend_from_slice(ending);
            assert_eq!(
                observed(csv(&bytes, true)),
                json!({"rows": 1, "types": ["string"], "status": "sampled", "truncated": true})
            );
        }
    }

    #[test]
    fn csv_drops_a_record_cut_inside_a_quoted_field() {
        let mut bytes = b"v\n1\n\"open".to_vec();
        bytes.resize(PREFIX_BYTES - 1, b'x');
        bytes.push(b'\n');
        assert_eq!(
            observed(csv(&bytes, true)),
            json!({"rows": 1, "types": ["integer"], "status": "sampled", "truncated": true})
        );
    }
}
