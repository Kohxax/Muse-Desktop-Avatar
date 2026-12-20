// Wire field numbers follow the Muse Gadget SDK's noise/{envelope,framing}.py.
use prost::Message;
#[derive(Message)]
pub struct Packet {
    #[prost(int64, tag = "1")]
    pub id: i64,
    #[prost(uint32, tag = "2")]
    pub index: u32,
    #[prost(uint32, tag = "3")]
    pub count: u32,
    #[prost(bytes, tag = "4")]
    pub data: Vec<u8>,
}
#[derive(Message)]
pub struct Request {
    #[prost(int32, tag = "1")]
    pub service: i32,
    #[prost(message, optional, tag = "2")]
    pub frame: Option<Frame>,
}
#[derive(Message)]
pub struct Reply {
    #[prost(message, optional, tag = "1")]
    pub frame: Option<Frame>,
}
#[derive(Message)]
pub struct Frame {
    #[prost(int64, tag = "1")]
    pub id: i64,
    #[prost(message, optional, tag = "2")]
    pub request: Option<Http>,
    #[prost(message, optional, tag = "3")]
    pub response: Option<Response>,
    #[prost(message, optional, tag = "4")]
    pub chunk: Option<Chunk>,
    #[prost(bytes, optional, tag = "5")]
    pub reset: Option<Vec<u8>>,
}
#[derive(Message)]
pub struct Header {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(string, tag = "2")]
    pub value: String,
}
#[derive(Message)]
pub struct Http {
    #[prost(string, tag = "1")]
    pub verb: String,
    #[prost(string, tag = "2")]
    pub path: String,
    #[prost(message, repeated, tag = "3")]
    pub headers: Vec<Header>,
    #[prost(bytes, tag = "4")]
    pub body: Vec<u8>,
    #[prost(bool, tag = "5")]
    pub end: bool,
}
#[derive(Message)]
pub struct Response {
    #[prost(int32, tag = "1")]
    pub status: i32,
    #[prost(message, repeated, tag = "2")]
    pub headers: Vec<Header>,
    #[prost(bytes, tag = "3")]
    pub body: Vec<u8>,
    #[prost(bool, tag = "4")]
    pub end: bool,
}
#[derive(Message)]
pub struct Chunk {
    #[prost(bytes, tag = "1")]
    pub body: Vec<u8>,
    #[prost(bool, tag = "2")]
    pub end: bool,
}
