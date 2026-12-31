use super::{label, MAX_RECORDS};
use iri_string::types::UriStr;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

const SCHEMAS: [&str; 2] = [
    "https://openlineage.io/spec/1-0-5/OpenLineage.json",
    "https://openlineage.io/spec/2-0-2/OpenLineage.json",
];
const MAX_DATASETS_PER_DIRECTION: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Name {
    pub namespace: String,
    pub name: String,
}

impl Name {
    fn valid(&self) -> bool {
        label(&self.namespace) && label(&self.name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(super) enum EventType {
    Start,
    Running,
    Complete,
    Abort,
    Fail,
    Other,
}

impl EventType {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Abort | Self::Fail)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    pub run_id: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Event {
    pub event_time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_type: Option<EventType>,
    pub producer: String,
    #[serde(rename = "schemaURL")]
    pub schema_url: String,
    pub run: Run,
    pub job: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<BTreeSet<Name>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<BTreeSet<Name>>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) enum Issue {
    Invalid,
    Unsupported,
    Limit,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Batch {
    pub events: Vec<Event>,
    pub invalid: usize,
    pub unsupported: usize,
    pub limited: bool,
    pub limited_records: usize,
    pub stripped: usize,
}

pub(super) fn parse(bytes: &[u8], jsonl: bool) -> Batch {
    let mut batch = Batch::default();
    if jsonl {
        for value in bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
            .map(serde_json::from_slice::<Value>)
        {
            if !batch.push(value) {
                break;
            }
        }
    } else {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Array(items)) => {
                for item in items {
                    if !batch.push(Ok(item)) {
                        break;
                    }
                }
            }
            value => {
                batch.push(value);
            }
        }
    }
    batch
}

impl Batch {
    fn push(&mut self, value: serde_json::Result<Value>) -> bool {
        if self.events.len() + self.invalid + self.unsupported + self.limited_records == MAX_RECORDS
        {
            self.limited = true;
            return false;
        }
        match value.map_err(|_| Issue::Invalid).and_then(parse_event) {
            Ok((event, stripped)) => {
                self.events.push(event);
                self.stripped += usize::from(stripped);
            }
            Err(Issue::Invalid) => self.invalid += 1,
            Err(Issue::Unsupported) => self.unsupported += 1,
            Err(Issue::Limit) => {
                self.limited = true;
                self.limited_records += 1;
            }
        }
        true
    }
}

fn parse_event(value: Value) -> Result<(Event, bool), Issue> {
    let raw_schema = value
        .get("schemaURL")
        .and_then(Value::as_str)
        .ok_or(Issue::Invalid)?;
    let (schema, pointer) = raw_schema.split_once('#').ok_or(Issue::Unsupported)?;
    if !SCHEMAS.contains(&schema) || !matches!(pointer, "/$defs/RunEvent" | "/definitions/RunEvent")
    {
        return Err(Issue::Unsupported);
    }
    for optional in ["eventType", "inputs", "outputs"] {
        if value.get(optional).is_some_and(Value::is_null) {
            return Err(Issue::Invalid);
        }
    }
    if ["inputs", "outputs"].into_iter().any(|field| {
        value
            .get(field)
            .and_then(Value::as_array)
            .is_some_and(|items| items.len() > MAX_DATASETS_PER_DIRECTION)
    }) {
        return Err(Issue::Limit);
    }
    let canonical = format!("{schema}#/$defs/RunEvent");
    let stripped = has_extra_fields(&value);
    let mut event: Event = serde_json::from_value(value).map_err(|_| Issue::Invalid)?;
    if !label(&event.event_time)
        || OffsetDateTime::parse(&event.event_time, &Rfc3339).is_err()
        || !label(&event.producer)
        || UriStr::new(&event.producer).is_err()
        || !event.job.valid()
        || event.run.run_id.len() != 36
        || event
            .inputs
            .iter()
            .chain(&event.outputs)
            .flatten()
            .any(|name| !name.valid())
    {
        return Err(Issue::Invalid);
    }
    event.run.run_id = uuid::Uuid::parse_str(&event.run.run_id)
        .map_err(|_| Issue::Invalid)?
        .hyphenated()
        .to_string();
    event.schema_url = canonical;
    Ok((event, stripped))
}

fn has_extra_fields(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| {
        fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "eventTime"
                    | "eventType"
                    | "producer"
                    | "schemaURL"
                    | "run"
                    | "job"
                    | "inputs"
                    | "outputs"
            )
        })
    }) || value
        .get("run")
        .and_then(Value::as_object)
        .is_some_and(|fields| fields.len() > 1)
        || value
            .get("job")
            .and_then(Value::as_object)
            .is_some_and(|fields| fields.len() > 2)
        || ["inputs", "outputs"]
            .into_iter()
            .filter_map(|key| value.get(key).and_then(Value::as_array))
            .flatten()
            .any(|item| item.as_object().is_some_and(|fields| fields.len() > 2))
}
