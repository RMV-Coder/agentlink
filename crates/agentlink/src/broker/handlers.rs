//! Request dispatch: one function per broker operation.

use serde_json::{Value, json};

use super::Shared;
use crate::wire::{ErrorCode, Request, Response};

/// Per-connection state.
#[derive(Debug)]
pub struct Conn {
    pub id: u64,
}

impl Conn {
    pub fn new(id: u64) -> Conn {
        Conn { id }
    }
}

type Reply = Result<Value, (ErrorCode, String)>;

pub fn handle(shared: &Shared, _conn: &mut Conn, req: Request) -> Response {
    let r: Reply = match req {
        Request::Ping => Ok(json!({ "pong": true, "version": env!("CARGO_PKG_VERSION") })),
        Request::Shutdown => {
            shared.request_shutdown();
            Ok(json!({ "shutting_down": true }))
        }
    };
    match r {
        Ok(data) => Response::Ok { data },
        Err((code, message)) => Response::Err { code, message },
    }
}

/// Called once when a connection closes.
pub fn disconnect(_shared: &Shared, _conn: &Conn) {}
