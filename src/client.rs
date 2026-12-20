use crate::{account, wire::*};
use anyhow::{Context, Result, bail, ensure};
use prost::Message as _;
use std::{collections::HashMap, net::TcpStream, time::Duration};
use tungstenite::{Message, WebSocket, client::IntoClientRequest, stream::MaybeTlsStream};
use uuid::Uuid;

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;
pub struct Client {
    #[allow(dead_code)]
    pub node: String,
    ws: Socket,
    cipher: snow::TransportState,
    next: i64,
    pending: HashMap<i64, (u32, u32, Vec<u8>)>,
}
fn binary(ws: &mut Socket) -> Result<Vec<u8>> {
    loop {
        match ws.read()? {
            Message::Binary(bytes) => return Ok(bytes.to_vec()),
            Message::Ping(_) => ws.flush()?,
            Message::Pong(_) => {}
            _ => bail!("セッションが終了しました"),
        }
    }
}
impl Client {
    pub fn open() -> Result<Self> {
        let (id, token, node) = account::vm()?;
        ensure!(
            id.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
            "VM ID"
        );
        let mut req =
            format!("wss://hatch.metaaivm.com/v1/noise?vm_id={id}").into_client_request()?;
        req.headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse()?);
        let tcp = TcpStream::connect("hatch.metaaivm.com:443")?;
        tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(15)))?;
        let (mut ws, _) = tungstenite::client_tls(req, tcp)
            .map_err(|_| anyhow::anyhow!("Muse WebSocket 接続失敗"))?;
        let builder = snow::Builder::new("Noise_XX_25519_AESGCM_SHA256".parse()?);
        let key = builder.generate_keypair()?;
        let mut handshake = builder.local_private_key(&key.private)?.build_initiator()?;
        let mut buf = vec![0; 65535];
        let len = handshake.write_message(&[], &mut buf)?;
        ws.send(Message::binary(buf[..len].to_vec()))?;
        handshake.read_message(&binary(&mut ws)?, &mut buf)?;
        let len = handshake.write_message(&[], &mut buf)?;
        ws.send(Message::binary(buf[..len].to_vec()))?;
        Ok(Self {
            node,
            ws,
            cipher: handshake.into_transport_mode()?,
            next: 0,
            pending: HashMap::new(),
        })
    }
    pub fn subscribe(&mut self) -> Result<Frame> {
        let id = self.send("/chat/subscribe", Some(b"{}".to_vec()))?;
        let frame = self.read()?;
        ensure!(
            frame.id == id
                && frame
                    .response
                    .as_ref()
                    .is_some_and(|r| r.status == 200 && !r.end),
            "購読エラー"
        );
        if let MaybeTlsStream::NativeTls(stream) = self.ws.get_mut() {
            stream
                .get_ref()
                .set_read_timeout(Some(Duration::from_millis(750)))?;
        }
        Ok(frame)
    }
    pub fn poll(&mut self) -> Result<Option<Frame>> {
        match self.read() {
            Err(e) if matches!(e.downcast_ref::<tungstenite::Error>(),Some(tungstenite::Error::Io(err)) if matches!(err.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut)) => {
                Ok(None)
            }
            other => other.map(Some),
        }
    }
    pub fn ping(&mut self) -> Result<()> {
        self.ws.send(Message::Ping(Default::default()))?;
        Ok(())
    }
    pub fn open_control(&mut self) -> Result<i64> {
        let header = |key: &str, value: &str| Header {
            key: key.into(),
            value: value.into(),
        };
        let headers = vec![
            header("x-app-id", "musegadget"),
            header("x-request-id", &Uuid::new_v4().to_string()),
        ];
        let request = Http {
            verb: "POST".into(),
            path: "/api/gadget/control".into(),
            headers,
            body: Vec::new(),
            end: false,
        };
        self.next += 1;
        let stream_id = self.next;
        let frame = Frame {
            id: stream_id,
            request: Some(request),
            ..Default::default()
        };
        self.send_frame(6, frame)?;
        Ok(stream_id)
    }
    pub fn send_chunk(
        &mut self,
        stream_id: i64,
        service: i32,
        body: Vec<u8>,
        end: bool,
    ) -> Result<()> {
        let frame = Frame {
            id: stream_id,
            chunk: Some(Chunk { body, end }),
            ..Default::default()
        };
        self.send_frame(service, frame)
    }
    fn send_frame(&mut self, service: i32, frame: Frame) -> Result<()> {
        let payload = Request {
            service,
            frame: Some(frame),
        }
        .encode_to_vec();
        ensure!(payload.len() <= 65489, "送信サイズ超過");
        self.next += 1;
        let packet = Packet {
            id: self.next,
            index: 0,
            count: 1,
            data: payload,
        }
        .encode_to_vec();
        let mut buf = vec![0; packet.len() + 16];
        self.cipher.write_message(&packet, &mut buf)?;
        self.ws.send(Message::binary(buf))?;
        Ok(())
    }
    pub fn send(&mut self, path: &str, body: Option<Vec<u8>>) -> Result<i64> {
        let header = |key: &str, value: &str| Header {
            key: key.into(),
            value: value.into(),
        };
        let mut headers = vec![
            header("x-app-id", "musegadget"),
            header("x-request-id", &Uuid::new_v4().to_string()),
        ];
        let verb = if body.is_some() {
            headers.push(header("Content-Type", "application/json"));
            "POST"
        } else {
            "GET"
        };
        if path == "/chat/subscribe" {
            headers.push(header("Accept", "application/x-ndjson"));
        }
        let request = Http {
            verb: verb.into(),
            path: path.into(),
            headers,
            body: body.unwrap_or_default(),
            end: true,
        };
        self.next += 1;
        let frame = Frame {
            id: self.next,
            request: Some(request),
            ..Default::default()
        };
        let payload = Request {
            service: if path.starts_with("/api/gadget/") {
                6
            } else {
                0
            },
            frame: Some(frame),
        }
        .encode_to_vec();
        ensure!(payload.len() <= 65489, "送信サイズ超過");
        let packet = Packet {
            id: self.next,
            index: 0,
            count: 1,
            data: payload,
        }
        .encode_to_vec();
        let mut buf = vec![0; packet.len() + 16];
        self.cipher.write_message(&packet, &mut buf)?;
        self.ws.send(Message::binary(buf))?;
        Ok(self.next)
    }
    pub fn read(&mut self) -> Result<Frame> {
        loop {
            let data = binary(&mut self.ws)?;
            let mut plain = vec![0; 65535];
            let n = self.cipher.read_message(&data, &mut plain)?;
            let p = Packet::decode(&plain[..n])?;
            ensure!(
                (1..=256).contains(&p.count) && p.index < p.count && p.data.len() <= 65489,
                "packet size"
            );
            let bytes = if p.count == 1 {
                p.data
            } else {
                ensure!(
                    self.pending.len() < 16 || self.pending.contains_key(&p.id),
                    "packet count"
                );
                let item = self.pending.entry(p.id).or_insert((0, p.count, Vec::new()));
                ensure!(item.0 == p.index && item.1 == p.count, "packet order");
                item.0 += 1;
                item.2.extend_from_slice(&p.data);
                if item.0 < p.count {
                    continue;
                }
                self.pending.remove(&p.id).unwrap().2
            };
            return Reply::decode(bytes.as_slice())?
                .frame
                .context("missing frame");
        }
    }
    pub fn get(&mut self, path: &str) -> Result<Vec<u8>> {
        let id = self.send(path, None)?;
        let mut buf = Vec::new();
        loop {
            let frame = self.read()?;
            if frame.id != id {
                continue;
            }
            let (body, end) = if let Some(r) = frame.response {
                ensure!(r.status == 200, "Muse HTTP {}", r.status);
                (r.body, r.end)
            } else if let Some(c) = frame.chunk {
                (c.body, c.end)
            } else {
                bail!("Muse stream reset")
            };
            ensure!(
                buf.len() + body.len() <= 32 * 1024 * 1024,
                "ファイルサイズ超過"
            );
            buf.extend(body);
            if end {
                return Ok(buf);
            }
        }
    }
}
