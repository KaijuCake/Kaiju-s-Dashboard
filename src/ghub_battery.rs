//! Optional read-only G HUB comparison for the G903 family. The unofficial
//! loopback interface can change; no fallback to a guessed identity, remote
//! network, credentials, writes, profile data, subscription, or installation.
//! Wire observations: https://github.com/bmrussell/LGBattery#lghub-api
//! GET battery route and regression evidence:
//! https://github.com/Ayerdi/PROX2-AutoSwitch/blob/main/SOURCES.md
//! The G HUB row is a user-selectable MODEL QUERY, not a physical identity.
//! It is tied to one independently observed receiver identity and never
//! replaces or merges the native row. Auto selection ignores the extra row.

use crate::peripherals::{
    BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, Transport,
};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::IntoClientRequest, protocol::WebSocketConfig};

const BUDGET: Duration = Duration::from_millis(1200);
const MAX_MESSAGE: usize = 64 * 1024;
const LIST_ID: &str = "7a73e03c-980a-4d4c-8ed8-4e12f6600001";
const BATTERY_ID: &str = "7a73e03c-980a-4d4c-8ed8-4e12f6600002";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Model {
    Original,
    Hero,
}

fn native_model(row: &PeripheralDevice) -> Option<Model> {
    if row.source != BatterySource::LogitechVoltageEstimate
        || !row.is_connected()
        || row.voltage_mv.is_none()
        || row.category != DeviceCategory::Mouse
        || row.transport != Transport::Wireless
        || !row.id.starts_with("logitech-lightspeed:")
    {
        return None;
    }
    let mut parts = row.id.rsplit(':');
    let serial = parts.next()?;
    if serial.len() != 8 || !serial.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match parts.next()? {
        "4067" => Some(Model::Original),
        "4087" => Some(Model::Hero),
        _ => None,
    }
}

fn candidate(value: &Value, model: Model) -> Option<String> {
    let infos = value.get("deviceInfos")?.as_array()?;
    if infos.len() > 64 {
        return None;
    }
    // Inspect only G903 candidates; require exactly one across all statuses.
    // A remembered second G903 makes G HUB's name/model-only lookup ambiguous.
    let rows: Vec<_> = infos
        .iter()
        .filter(|r| {
            r.get("extendedDisplayName")
                .and_then(Value::as_str)
                .is_some_and(|name| {
                    name.split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|p| p.eq_ignore_ascii_case("G903"))
                })
        })
        .collect();
    let [row] = rows.as_slice() else {
        return None;
    };
    let name = row.get("extendedDisplayName")?.as_str()?;
    // Match the explicit model variant, never auto-merge by friendly name.
    let hero = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|p| p.eq_ignore_ascii_case("HERO"));
    if hero != (model == Model::Hero)
        || !row
            .get("deviceType")?
            .as_str()?
            .eq_ignore_ascii_case("MOUSE")
        || row.pointer("/capabilities/hasBatteryStatus")?.as_bool() != Some(true)
        || row.get("state")?.as_str()? != "ACTIVE"
    {
        return None;
    }
    let id = row.get("id")?.as_str()?;
    if id.len() > 32
        || !id.starts_with("dev")
        || id.len() <= 3
        || !id[3..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(id.to_owned())
}

fn reading(value: &Value, id: &str) -> Option<(u8, Option<bool>)> {
    if value.get("deviceId")?.as_str()? != id
        || value.get("simpleBattery").and_then(Value::as_bool) == Some(true)
        || value.get("chargingError").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let raw = value.get("percentage")?.as_u64()?;
    if raw > 100 {
        return None;
    }
    Some((raw as u8, value.get("charging").and_then(Value::as_bool)))
}

struct DeadlineSocket {
    stream: TcpStream,
    deadline: Instant,
}
impl DeadlineSocket {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "G HUB read expired"))
    }
}
impl Read for DeadlineSocket {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(data)
    }
}
impl Write for DeadlineSocket {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn get(socket: &mut WebSocket<DeadlineSocket>, path: &str, id: &str) -> Option<Value> {
    socket
        .send(Message::Text(
            json!({"msgId":id,"verb":"GET","path":path})
                .to_string()
                .into(),
        ))
        .ok()?;
    for _ in 0..8 {
        let msg = socket.read().ok()?;
        let Message::Text(text) = msg else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return None;
        };
        if value.get("msgId").and_then(Value::as_str) != Some(id)
            || value.get("path").and_then(Value::as_str) != Some(path)
        {
            continue;
        }
        // Never accept broadcasts or error responses as a correlated GET.
        if value.get("verb").and_then(Value::as_str) == Some("BROADCAST") {
            return None;
        }
        return value.get("payload").cloned();
    }
    None
}

fn query_at(
    addr: SocketAddr,
    model: Model,
    active: &dyn Fn() -> bool,
) -> Option<(u8, Option<bool>)> {
    if !active() || !addr.ip().is_loopback() {
        return None;
    }
    let deadline = Instant::now() + BUDGET;
    let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(250)).ok()?;
    let mut request = format!("ws://{addr}/").into_client_request().ok()?;
    let headers = request.headers_mut();
    headers.insert("origin", "file://".parse().ok()?);
    headers.insert("sec-websocket-protocol", "json".parse().ok()?);
    headers.insert("cache-control", "no-cache".parse().ok()?);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (mut socket, response) = tungstenite::client::client_with_config(
        request,
        DeadlineSocket { stream, deadline },
        Some(config),
    )
    .ok()?;
    if response
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        != Some("json")
        || !active()
    {
        return None;
    }
    let id = candidate(&get(&mut socket, "/devices/list", LIST_ID)?, model)?;
    if !active() {
        return None;
    }
    let path = format!("/battery/{id}/state");
    let value = get(&mut socket, &path, BATTERY_ID)?;
    if !active() {
        return None;
    }
    reading(&value, &id)
}

pub(crate) fn append_query(
    rows: &mut Vec<PeripheralDevice>,
    note: Option<String>,
    active: &dyn Fn() -> bool,
) -> Option<String> {
    let eligible: Vec<_> = rows
        .iter()
        .filter_map(|row| native_model(row).map(|m| (row, m)))
        .collect();
    let [(row, model)] = eligible.as_slice() else {
        return note;
    };
    let (level, charging) = match query_at(SocketAddr::from(([127, 0, 0, 1], 9010)), *model, active)
    {
        Some(value) => value,
        None => {
            return Some(match note {
                Some(note) => {
                    format!("{note} G HUB live G903 query unavailable; voltage estimate retained.")
                }
                None => "G HUB live G903 query unavailable; voltage estimate retained.".into(),
            });
        }
    };
    // Explicitly selectable, independently named query scoped to the same
    // stable receiver observation. No auto substitution or serial assumption.
    rows.push(PeripheralDevice {
        id: format!("g903-model:{}", row.id),
        container_id: None,
        name: match model {
            Model::Original => "G903 · G HUB (unique model)",
            Model::Hero => "G903 HERO · G HUB (unique model)",
        }
        .into(),
        category: DeviceCategory::Mouse,
        transport: Transport::Wireless,
        connection: ConnectionStatus::Connected,
        battery: Some(level),
        voltage_mv: None,
        source: BatterySource::LogitechGHubQuery,
        charging,
    });
    Some(match note {
        Some(note) => format!(
            "{note} G HUB comparison available. Choose Use G HUB reading for its reported percentage."
        ),
        None => "G HUB comparison available. Choose Use G HUB reading for its reported percentage."
            .into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn descriptor(name: &str, id: &str) -> Value {
        json!({"extendedDisplayName":name,"id":id,"deviceType":"MOUSE","state":"ACTIVE","capabilities":{"hasBatteryStatus":true}})
    }
    #[test]
    fn inventory_must_match_unique_active_g903_model_and_valid_endpoint_id() {
        let correct = descriptor(
            "G903 LIGHTSPEED Wireless Gaming Mouse w/ HERO",
            "dev00000001",
        );
        assert_eq!(
            candidate(&json!({"deviceInfos":[correct.clone()]}), Model::Hero),
            Some("dev00000001".into())
        );
        assert!(candidate(&json!({"deviceInfos":[correct.clone()]}), Model::Original).is_none());
        assert!(
            candidate(
                &json!({"deviceInfos":[correct.clone(),correct]}),
                Model::Hero
            )
            .is_none()
        );
        assert!(
            candidate(
                &json!({"deviceInfos":[descriptor("G903 HERO","dev/../../settings")]}),
                Model::Hero
            )
            .is_none()
        );
        let mut offline = descriptor("G903 HERO", "dev1");
        offline["state"] = json!("INACTIVE");
        assert!(candidate(&json!({"deviceInfos":[offline]}), Model::Hero).is_none());
    }
    #[test]
    fn exact_numeric_g_hub_readback_rejects_foreign_invalid_and_coarse_reports() {
        assert_eq!(
            reading(
                &json!({"deviceId":"dev1","percentage":61,"charging":false}),
                "dev1"
            ),
            Some((61, Some(false)))
        );
        for value in [
            json!({"deviceId":"dev2","percentage":61}),
            json!({"deviceId":"dev1","percentage":101}),
            json!({"deviceId":"dev1","percentage":-1}),
            json!({"deviceId":"dev1","percentage":50,"simpleBattery":true}),
        ] {
            assert!(reading(&value, "dev1").is_none());
        }
    }
    #[test]
    fn localhost_websocket_reads_only_correlated_inventory_and_battery_getters() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut ws = tungstenite::accept_hdr(
                stream,
                |req: &tungstenite::handshake::server::Request,
                 mut res: tungstenite::handshake::server::Response| {
                    assert_eq!(req.headers()["sec-websocket-protocol"], "json");
                    res.headers_mut()
                        .insert("sec-websocket-protocol", "json".parse().unwrap());
                    Ok(res)
                },
            )
            .unwrap();
            for (path, id, payload) in [
                (
                    "/devices/list",
                    LIST_ID,
                    json!({"deviceInfos":[descriptor("G903 HERO","dev1")]}),
                ),
                (
                    "/battery/dev1/state",
                    BATTERY_ID,
                    json!({"deviceId":"dev1","percentage":61,"charging":false}),
                ),
            ] {
                let request: Value =
                    serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(request, json!({"msgId":id,"verb":"GET","path":path}));
                ws.send(Message::Text(
                    json!({"msgId":id,"path":path,"verb":"RESPONSE","payload":payload})
                        .to_string()
                        .into(),
                ))
                .unwrap();
            }
        });
        assert_eq!(
            query_at(addr, Model::Hero, &|| true),
            Some((61, Some(false)))
        );
        server.join().unwrap();
    }
}
