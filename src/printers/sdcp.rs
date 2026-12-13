//! SDCP v3.0.0, the protocol Elegoo's resin printers speak: the discovery probe and its
//! replies, the request envelope, and reading what a printer sends.
//!
//! Everything a printer sends is read leniently. A field in an unexpected form reads as
//! missing, so it shows as unknown and never fails the whole message
//! (testdata/sdcp/ holds what the printers really send).

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

/// The discovery probe, broadcast to UDP port 3000.
pub const PROBE: &[u8] = b"M99999";

/// SDCP commands.
pub const CMD_STATUS: u32 = 0;
pub const CMD_ATTRIBUTES: u32 = 1;
pub const CMD_VIDEO: u32 = 386;

/// Who a printer says it is, in a discovery reply or its attributes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Identity {
    pub mainboard_id: Option<String>,
    pub name: Option<String>,
    pub machine_name: Option<String>,
}

/// Reads a reply to the discovery probe. One that isn't JSON still marks a printer, just
/// without names.
pub fn parse_discovery_reply(bytes: &[u8]) -> Identity {
    let Ok(reply) = serde_json::from_slice::<Value>(bytes) else {
        return Identity::default();
    };
    let data = reply.get("Data").unwrap_or(&reply);
    Identity {
        mainboard_id: string(data.get("MainboardID")),
        name: string(data.get("Name")),
        machine_name: string(data.get("MachineName")),
    }
}

/// A request ready to send, and the id its response will echo.
pub struct Request {
    pub id: String,
    pub text: String,
}

/// Builds the SDCP request envelope for command `cmd`.
pub fn request(mainboard_id: Option<&str>, cmd: u32, data: Value) -> Request {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mainboard_id = mainboard_id.unwrap_or("");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let text = json!({
        "Id": "",
        "Data": {
            "Cmd": cmd,
            "Data": data,
            "RequestID": id,
            "MainboardID": mainboard_id,
            "TimeStamp": now,
            "From": 0,
        },
        "Topic": format!("sdcp/request/{mainboard_id}"),
    })
    .to_string();
    Request { id, text }
}

/// What one message from a printer means to the connection that received it.
#[derive(Debug, PartialEq)]
pub enum Message {
    /// A status report. `status` is `None` when it carries no data.
    Status {
        status: Option<Status>,
        mainboard_id: Option<String>,
    },
    /// The printer's attributes; only its names matter here.
    Attributes(Identity),
    /// Anything else, such as the response every request gets.
    Other,
}

/// Tells a printer's messages apart, as the Python did: the topic first, then the keys.
/// `None` when the text isn't JSON.
pub fn classify(text: &str) -> Option<Message> {
    let message: Value = serde_json::from_str(text).ok()?;
    let topic = message.get("Topic").and_then(Value::as_str).unwrap_or("");
    if topic.contains("status") || message.get("Status").is_some() {
        let mainboard_id = string(message.get("MainboardID")).or_else(|| {
            message
                .get("Data")
                .and_then(|d| string(d.get("MainboardID")))
        });
        return Some(Message::Status {
            status: Status::from_message(&message),
            mainboard_id,
        });
    }
    if topic.contains("attributes") || message.get("Attributes").is_some() {
        let attributes = message.get("Attributes");
        return Some(Message::Attributes(Identity {
            mainboard_id: None,
            name: attributes.and_then(|a| string(a.get("Name"))),
            machine_name: attributes.and_then(|a| string(a.get("MachineName"))),
        }));
    }
    Some(Message::Other)
}

/// The payload of the response to request `request_id`, if `text` is that response. As in
/// the Python, a response to command `cmd` also counts, in case the printer doesn't echo
/// the id.
pub fn response_to(text: &str, request_id: &str, cmd: u32) -> Option<Value> {
    let message: Value = serde_json::from_str(text).ok()?;
    let data = message.get("Data")?;
    let echoed = data.get("RequestID").and_then(Value::as_str) == Some(request_id);
    let same_cmd = data.get("Cmd").and_then(Value::as_f64) == Some(f64::from(cmd));
    if !(echoed || same_cmd) {
        return None;
    }
    Some(
        data.get("Data")
            .cloned()
            .unwrap_or(Value::Object(Map::new())),
    )
}

/// A printer's status, every field optional.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// `CurrentStatus`: machine status codes. The printers send a list; a single number
    /// reads as a list of one. A code that isn't a number is left out.
    pub current_status: Option<Vec<i64>>,
    /// `PrintInfo`, when it is there and not empty.
    pub print_info: Option<PrintInfo>,
    /// `TempOfUVLED`, in °C.
    pub uv_led_temp: Option<f64>,
}

/// `PrintInfo`: the current (or last) print.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrintInfo {
    /// The print status code.
    pub status: Option<i64>,
    pub filename: Option<String>,
    pub current_layer: Option<i64>,
    pub total_layer: Option<i64>,
    /// Milliseconds printed so far.
    pub current_ticks: Option<i64>,
    /// The slicer's estimate of the whole print, in milliseconds.
    pub total_ticks: Option<i64>,
    pub error_number: Option<i64>,
}

impl Status {
    /// Reads a status message, or the `Status` object on its own. `None` when there is no
    /// data, as when a printer has sent nothing yet.
    pub fn from_message(message: &Value) -> Option<Status> {
        let inner = message.get("Status").unwrap_or(message);
        let fields = inner.as_object().filter(|o| !o.is_empty())?;
        let current_status = fields.get("CurrentStatus").and_then(|v| match v {
            Value::Array(codes) => Some(codes.iter().filter_map(|c| int(Some(c))).collect()),
            Value::Null => None,
            one => int(Some(one)).map(|code| vec![code]),
        });
        let print_info = fields
            .get("PrintInfo")
            .and_then(Value::as_object)
            .filter(|o| !o.is_empty())
            .map(PrintInfo::from_fields);
        Some(Status {
            current_status,
            print_info,
            uv_led_temp: float(fields.get("TempOfUVLED")),
        })
    }
}

impl PrintInfo {
    /// Reads a `PrintInfo` object. Anything else reads as an empty one.
    #[cfg(test)]
    pub fn from_json(value: &Value) -> PrintInfo {
        value
            .as_object()
            .map(PrintInfo::from_fields)
            .unwrap_or_default()
    }

    fn from_fields(fields: &Map<String, Value>) -> PrintInfo {
        PrintInfo {
            status: int(fields.get("Status")),
            filename: string(fields.get("Filename")),
            current_layer: int(fields.get("CurrentLayer")),
            total_layer: int(fields.get("TotalLayer")),
            current_ticks: int(fields.get("CurrentTicks")),
            total_ticks: int(fields.get("TotalTicks")),
            error_number: int(fields.get("ErrorNumber")),
        }
    }
}

/// A whole number, from a JSON number or a string holding one. A fraction is cut off, as
/// Python's `int()` does.
pub fn int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A number, from a JSON number or a string holding one.
pub fn float(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A non-empty string.
fn string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{sdcp_messages, testdata};

    #[test]
    fn reads_both_discovery_replies() {
        let left = parse_discovery_reply(testdata("sdcp/discovery-left.json").as_bytes());
        assert_eq!(left.name.as_deref(), Some("resin-left"));
        assert_eq!(left.machine_name.as_deref(), Some("Saturn 4 Ultra"));
        assert_eq!(left.mainboard_id.as_deref(), Some("0123456789ab0011"));
        assert_eq!(parse_discovery_reply(b"not json"), Identity::default());
        let bare = parse_discovery_reply(br#"{"Name": "bare", "MainboardID": ""}"#);
        assert_eq!(bare.name.as_deref(), Some("bare"));
        assert_eq!(bare.mainboard_id, None, "an empty id is no id");
    }

    #[test]
    fn classifies_a_recorded_printing_session() {
        let messages = sdcp_messages("sdcp/session-printing.tsv");
        let kinds: Vec<_> = messages.iter().map(|m| classify(m)).collect();
        assert!(
            matches!(kinds[0], Some(Message::Other)),
            "the response to cmd 1"
        );
        assert_eq!(
            kinds[1],
            Some(Message::Attributes(Identity {
                mainboard_id: None,
                name: Some("resin-right".into()),
                machine_name: Some("Saturn 4 Ultra".into()),
            }))
        );
        let Some(Some(Message::Status {
            status: Some(status),
            mainboard_id,
        })) = kinds
            .iter()
            .find(|k| matches!(k, Some(Message::Status { .. })))
        else {
            panic!("no status in the session: {kinds:?}");
        };
        assert_eq!(mainboard_id.as_deref(), Some("0123456789ab0012"));
        assert_eq!(status.current_status, Some(vec![1]));
        let info = status.print_info.as_ref().unwrap();
        assert_eq!(info.status, Some(3));
        assert_eq!(
            (info.current_layer, info.total_layer),
            (Some(268), Some(722))
        );
        assert_eq!(info.filename.as_deref(), Some("example_part.goo"));
        assert!(status.uv_led_temp.unwrap() > 30.0);
    }

    #[test]
    fn reads_odd_fields_as_missing_instead_of_failing() {
        let status = Status::from_message(&json!({"Status": {
            "CurrentStatus": [1, "2", null, "x"],
            "TempOfUVLED": "hot",
            "PrintInfo": {"CurrentLayer": "268", "TotalLayer": 722.9, "TotalTicks": "soon", "Filename": 5},
        }}))
        .unwrap();
        assert_eq!(status.current_status, Some(vec![1, 2]));
        assert_eq!(status.uv_led_temp, None);
        let info = status.print_info.unwrap();
        assert_eq!(
            (info.current_layer, info.total_layer),
            (Some(268), Some(722))
        );
        assert_eq!((info.total_ticks, info.filename), (None, None));
        assert_eq!(Status::from_message(&json!({})), None);
        assert_eq!(Status::from_message(&json!({"Status": {}})), None);
        assert_eq!(Status::from_message(&json!({"Status": null})), None);
        assert_eq!(
            Status::from_message(&json!({"CurrentStatus": 1}))
                .unwrap()
                .current_status,
            Some(vec![1]),
            "a bare Status object, and a single code"
        );
    }

    #[test]
    fn finds_the_video_response_and_its_url() {
        let messages = sdcp_messages("sdcp/video-enable.tsv");
        let payload = response_to(&messages[0], "some other id", CMD_VIDEO).unwrap();
        assert_eq!(payload["Ack"], 0);
        assert_eq!(payload["VideoUrl"], "rtsp://192.0.2.11:554/video");
        let disable = sdcp_messages("sdcp/video-disable.tsv");
        assert_eq!(
            response_to(&disable[0], "x", CMD_VIDEO),
            None,
            "attributes first"
        );
        assert!(response_to(&disable[1], "x", CMD_VIDEO).is_some());
        let status = &sdcp_messages("sdcp/session-idle.tsv")[3];
        assert_eq!(response_to(status, "x", CMD_VIDEO), None);
    }

    #[test]
    fn builds_the_request_envelope() {
        let request = request(Some("0123456789ab0011"), CMD_VIDEO, json!({"Enable": 1}));
        let sent: Value = serde_json::from_str(&request.text).unwrap();
        assert_eq!(sent["Topic"], "sdcp/request/0123456789ab0011");
        assert_eq!(sent["Data"]["Cmd"], 386);
        assert_eq!(sent["Data"]["RequestID"], request.id.as_str());
        assert_eq!(request.id.len(), 32);
        assert_eq!(sent["Data"]["Data"]["Enable"], 1);
        assert_eq!(sent["Id"], "");
        assert_eq!(sent["Data"]["From"], 0);
    }
}
