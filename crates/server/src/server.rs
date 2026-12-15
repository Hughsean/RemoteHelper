use crate::handlers;
use crate::protocol::{frame::encode_response, handshake::perform_handshake};
use crate::state::AppState;
use anyhow::Result;
use base64::prelude::*;
use common::{
    Request, Response,
    transport::{FrameResult, recv_frame, send_encoded_frame},
};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout_at};
use tracing::{debug, error, warn};

const AUTHENTICATION_TIMEOUT: Duration = Duration::from_secs(30);

pub async fn handle_connection(socket: TcpStream, state: AppState) {
    let result = handle_connection_inner(socket, &state).await;
    state.active_connections.fetch_sub(1, Ordering::Relaxed);
    if let Err(e) = result {
        error!("Connection error: {e}");
    }
}

async fn handle_connection_inner(mut socket: TcpStream, state: &AppState) -> Result<()> {
    socket.set_nodelay(true)?;
    let idle_timeout = Duration::from_secs(state.config.server.connection_timeout_secs);
    let auth_deadline = Instant::now() + AUTHENTICATION_TIMEOUT;
    let Ok(handshake) = timeout_at(
        auth_deadline,
        perform_handshake(&mut socket, &state.identity),
    )
    .await
    else {
        debug!("Handshake timed out");
        return Ok(());
    };
    let (mut crypto, transcript_hash) = handshake?;
    let mut authenticated_key: Option<String> = None;
    let mut current_challenge = None;
    let mut history_session = handlers::history::HistorySession::default();
    let mut sampling_lease = None;
    let mut buf = [0u8; 10 * 1024];

    // 协议没有请求编号，同一连接上按请求顺序回复。历史同步使用独立连接。
    loop {
        let authenticating = authenticated_key.is_none();
        let deadline = || {
            if authenticating {
                auth_deadline
            } else {
                Instant::now() + idle_timeout
            }
        };
        let Ok(frame) = timeout_at(
            deadline(),
            recv_frame::<Request>(&mut socket, &mut crypto, &mut buf),
        )
        .await
        else {
            debug!("Request timed out");
            return Ok(());
        };
        if authenticating && Instant::now() >= auth_deadline {
            return Ok(());
        }
        let response = match frame? {
            FrameResult::Closed => return Ok(()),
            FrameResult::Invalid(msg) => Response::Error(msg),
            FrameResult::Message(req) => match req {
                Request::GetChallenge | Request::Login { .. } if !authenticating => {
                    Response::Error("连接已认证".into())
                }
                Request::GetChallenge => {
                    let nonce: [u8; 32] = rand::random();
                    current_challenge = Some(nonce);
                    Response::Challenge(BASE64_STANDARD.encode(nonce))
                }
                Request::Login {
                    public_key,
                    signature,
                } => {
                    // 无论验签成败，挑战只能用一次。
                    match current_challenge.take() {
                        Some(nonce)
                            if handlers::verify_login(
                                state,
                                &public_key,
                                &signature,
                                &nonce,
                                &transcript_hash,
                            ) =>
                        {
                            authenticated_key = Some(public_key);
                            Response::Ok
                        }
                        Some(_) => {
                            warn!("Authentication rejected");
                            Response::Error("认证失败".into())
                        }
                        None => Response::Error("未请求挑战".into()),
                    }
                }
                Request::History(request) => Response::History(
                    handlers::history::handle(
                        state,
                        &mut history_session,
                        authenticated_key.as_deref(),
                        &request,
                    )
                    .await,
                ),
                _ if authenticating => Response::Error("未授权".into()),
                Request::GetStatus { interval_ms } => {
                    let lease = sampling_lease.get_or_insert_with(|| state.monitor.lease());
                    lease.renew(interval_ms);
                    handlers::system::get_status(state).await
                }
                Request::ListServices => handlers::list_services(state).await,
                Request::ControlService { id, action } => {
                    handlers::control_service(state, id, action).await
                }
                Request::AddService {
                    description,
                    exe_path,
                    args,
                } => handlers::add_service(state, description, exe_path, args).await,
                Request::QueryPath { path } => {
                    tokio::task::spawn_blocking(move || handlers::query_path_suggestions(&path))
                        .await?
                }
            },
        };
        let bytes = encode_response(&response)?;
        let Ok(sent) = timeout_at(
            deadline(),
            send_encoded_frame(&mut socket, &mut crypto, &bytes),
        )
        .await
        else {
            debug!("Response timed out");
            return Ok(());
        };
        sent?;
    }
}
