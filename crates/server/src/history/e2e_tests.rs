use std::{
    fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, atomic::Ordering},
    time::Duration,
};

use ::history::{
    Catalog, ClockEvidence, DAY_HEADER_LEN, DayHeader, FileContext, FileKind, Frame, Packet,
    Session, decode_packet,
};
use base64::prelude::*;
use common::{
    Handshake, Request, Response, SampleIdentity,
    crypto::{CryptoSession, generate_ephemeral},
    history_api::{
        DirectoryEntry, EditableHistory, HISTORY_FRAME_LIMIT, HistoryErrorCode, HistoryRequest,
        HistoryResponse, PacketPage, SettingsRevision, TailCursor,
    },
    server_auth::{HANDSHAKE_MAX, PROTOCOL_VERSION, decode_base64, login_message},
    transport::{FrameResult, recv_frame, send_frame},
};
use ed25519_dalek::{Signer, SigningKey};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use x25519_dalek::PublicKey;

use super::{Inbox, ReadState, RecorderHandle, RecorderOptions, Sample, StorageState, Store};
use crate::{
    config::{AppConfig, HistoryConfig, ServerConfig},
    identity::ServerIdentity,
    state::AppState,
};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION: Session = Session {
    session_id: [42; 16],
    boot_id: Some([12; 16]),
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "remotehelper-history-e2e-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn public_key(key: &SigningKey) -> String {
    BASE64_STANDARD.encode(key.verifying_key().to_bytes())
}

fn fixture(path: &Path, key: &SigningKey) -> (Store, AppState, String) {
    let read = Arc::new(RwLock::new(ReadState::new(path.to_owned())));
    let store = Store::open(path.to_owned(), read.clone()).unwrap();
    read.write().unwrap().set_storage(StorageState::Recording);
    // 直接驱动真实存储，使追加和封存可确定，不启动后台采样或等待计时器。
    let recorder = RecorderHandle {
        read,
        inbox: Arc::new(Inbox {
            pending: Mutex::default(),
            ready: Default::default(),
        }),
    };
    let config = AppConfig {
        server: ServerConfig {
            frpc_enabled: false,
            local_port: 0,
            frpc_exe_path: String::new(),
            frpc_args: vec![],
            authorized_keys: vec![public_key(key)],
            startup_delay_secs: 0,
            max_connections: 1,
            connection_timeout_secs: 60,
            health_check_url: None,
        },
        history: HistoryConfig {
            dir: path.to_owned(),
            ..HistoryConfig::default()
        },
        service: vec![],
    };
    let identity = ServerIdentity::for_test();
    let pin = identity.fingerprint();
    let state = AppState::new(config, identity, Some(recorder), b"");
    (store, state, pin)
}

struct Client {
    socket: TcpStream,
    crypto: CryptoSession,
    transcript: [u8; 32],
    buffer: Vec<u8>,
}

impl Client {
    async fn connect(state: AppState, pin: &str) -> (Self, JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            drop(listener);
            state.active_connections.fetch_add(1, Ordering::Relaxed);
            crate::server::handle_connection(socket, state).await;
        });
        // 使用共享帧编解码而非客户端历史封装，以便验证服务端自身的访问控制。
        let client = timeout(IO_TIMEOUT, async {
            let mut socket = TcpStream::connect(address).await.unwrap();
            let (secret, ephemeral) = generate_ephemeral();
            let hello = serde_json::to_vec(&Handshake::ClientHello {
                public_key: BASE64_STANDARD.encode(ephemeral.as_bytes()),
                version: PROTOCOL_VERSION,
            })
            .unwrap();
            socket.write_u32(hello.len() as u32).await.unwrap();
            socket.write_all(&hello).await.unwrap();
            let len = socket.read_u32().await.unwrap() as usize;
            assert!((1..=HANDSHAKE_MAX).contains(&len));
            let mut reply = vec![0; len];
            socket.read_exact(&mut reply).await.unwrap();
            let Handshake::ServerHello { public_key, proof } =
                serde_json::from_slice(&reply).unwrap()
            else {
                panic!("应返回 ServerHello");
            };
            let server_key = decode_base64(&public_key).unwrap();
            let (identity, transcript) = proof.verify(ephemeral.as_bytes(), &server_key).unwrap();
            assert_eq!(identity.fingerprint, pin);
            let shared = secret.diffie_hellman(&PublicKey::from(server_key));
            Self {
                socket,
                crypto: CryptoSession::new(shared.to_bytes(), false),
                transcript,
                buffer: vec![0; HISTORY_FRAME_LIMIT],
            }
        })
        .await
        .expect("测试握手超时");
        (client, server)
    }

    async fn request(&mut self, request: Request) -> Response {
        timeout(IO_TIMEOUT, async {
            send_frame(&mut self.socket, &mut self.crypto, &request)
                .await
                .unwrap();
            match recv_frame(&mut self.socket, &mut self.crypto, &mut self.buffer)
                .await
                .unwrap()
            {
                FrameResult::Message(response) => response,
                FrameResult::Invalid(detail) => panic!("响应帧无效：{detail}"),
                FrameResult::Closed => panic!("读取响应前连接已关闭：{request:?}"),
            }
        })
        .await
        .unwrap_or_else(|_| panic!("等待响应超时：{request:?}"))
    }

    async fn challenge(&mut self) -> [u8; 32] {
        let Response::Challenge(nonce) = self.request(Request::GetChallenge).await else {
            panic!("登录需要挑战");
        };
        decode_base64(&nonce).unwrap()
    }

    async fn login(&mut self, key: &SigningKey) -> Response {
        let nonce = self.challenge().await;
        self.request(signed_login(key, &login_message(&nonce, &self.transcript)))
            .await
    }

    async fn history(&mut self, request: HistoryRequest) -> HistoryResponse {
        match self.request(Request::History(request)).await {
            Response::History(response) => response,
            other => panic!("应返回历史响应，实际返回 {other:?}"),
        }
    }

    async fn close(self, server: JoinHandle<()>) {
        drop(self);
        timeout(IO_TIMEOUT, server)
            .await
            .expect("测试连接未关闭")
            .unwrap();
    }
}

fn signed_login(key: &SigningKey, message: &[u8]) -> Request {
    Request::Login {
        public_key: public_key(key),
        signature: BASE64_STANDARD.encode(key.sign(message).to_bytes()),
    }
}

fn assert_error(response: HistoryResponse, expected: HistoryErrorCode) {
    match response {
        HistoryResponse::Error(error) => assert_eq!(error.code, expected, "{error:?}"),
        other => panic!("应返回历史错误 {expected:?}，实际返回 {other:?}"),
    }
}

async fn tail(client: &mut Client, cursor: Option<TailCursor>) -> PacketPage {
    match client.history(HistoryRequest::Tail { cursor }).await {
        HistoryResponse::Tail(page) => page,
        other => panic!("应返回尾部页，实际返回 {other:?}"),
    }
}

fn page_bytes(page: &PacketPage) -> Vec<u8> {
    let bytes = BASE64_STANDARD.decode(&page.bytes).unwrap();
    assert!(page.offset <= page.next_offset && page.next_offset <= page.through);
    assert_eq!(page.next_offset - page.offset, bytes.len() as u64);
    if let Some(cursor) = page.tail_cursor {
        assert_eq!(cursor.offset, page.next_offset);
        assert_eq!(cursor.through, page.through);
    }
    bytes
}

fn sample(seq: u64) -> Sample {
    let time_ms = 1_000 * seq as i64;
    Sample {
        session: SESSION,
        frame: Frame {
            sample_seq: seq,
            time_ms,
            period_ms: 1_000,
            clock: ClockEvidence {
                wall_ms: Some(time_ms),
                tick_ms: Some(time_ms as u64),
                awake_ms: Some(time_ms as u64),
            },
            values: vec![None; Catalog::standard(1).channels.len()],
        },
    }
}

fn decoded_samples(bytes: &[u8], kind: FileKind) -> Vec<(SampleIdentity, i64)> {
    DayHeader::decode(bytes).unwrap();
    let mut context = FileContext::new(kind);
    let mut samples = Vec::new();
    let mut offset = DAY_HEADER_LEN;
    while offset < bytes.len() {
        let (raw, used) = decode_packet(&bytes[offset..]).unwrap();
        let mut push = |session: &Session, frame: Frame| {
            samples.push((
                SampleIdentity {
                    session_id: session.session_id,
                    sample_seq: frame.sample_seq,
                },
                frame.time_ms,
            ));
        };
        match context.decode_at(offset as u64, &raw).unwrap() {
            Packet::Frame(frame) => push(context.current_session().unwrap().1, frame),
            Packet::Block(block) => {
                let session = context.session(block.session_ref).unwrap();
                for frame in block.frames {
                    push(session, frame);
                }
            }
            _ => {}
        }
        offset += used;
    }
    samples
}

#[tokio::test]
async fn minimal_server_config_allows_signed_login_without_frpc() {
    let key = SigningKey::from_bytes(&[29; 32]);
    let config: AppConfig = toml::from_str(&format!(
        "[server]\nlocal_port = 0\nauthorized_keys = [\"{}\"]",
        public_key(&key)
    ))
    .unwrap();
    assert!(!config.server.frpc_enabled);
    assert_eq!(config.server.frpc_exe_path, "frpc.exe");
    let state = AppState::new(config, ServerIdentity::for_test(), None, &[]);
    crate::process::start_tunnel(&state).await.unwrap();
    assert!(state.tunnel_process.lock().await.is_none());
    let pin = state.identity.fingerprint();
    let (mut client, server) = Client::connect(state, &pin).await;
    assert!(matches!(client.login(&key).await, Response::Ok));
    client.close(server).await;
}

#[tokio::test]
async fn active_connection_outlives_idle_timeout_and_closes_when_idle() {
    let dir = TempDir::new();
    let key = SigningKey::from_bytes(&[28; 32]);
    let (_store, mut state, pin) = fixture(&dir.0, &key);
    Arc::make_mut(&mut state.config)
        .server
        .connection_timeout_secs = 2;
    let connections = state.active_connections.clone();
    let (mut client, mut server) = Client::connect(state, &pin).await;
    assert!(matches!(client.login(&key).await, Response::Ok));

    // 用原连接持续轮询 2.5 秒，跨过原先的 2 秒总寿命。
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(matches!(
            client.history(HistoryRequest::Summary).await,
            HistoryResponse::Summary(_)
        ));
    }

    assert_eq!(connections.load(Ordering::Relaxed), 1);
    assert!(timeout(Duration::from_secs(1), &mut server).await.is_err());
    timeout(Duration::from_secs(4), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(connections.load(Ordering::Relaxed), 0);
    assert_eq!(
        timeout(IO_TIMEOUT, client.socket.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn signed_history_preserves_sample_identity_across_tail_and_seal() {
    let dir = TempDir::new();
    let key = SigningKey::from_bytes(&[27; 32]);
    let (mut store, state, pin) = fixture(&dir.0, &key);
    let options = RecorderOptions {
        enabled: true,
        seal_interval: Duration::from_secs(300),
        retention_days: 30,
        retention_bytes: 0,
        compression_level: 3,
    };
    let first = sample(1);
    let second = sample(2);
    store.record(&first, &[], &options).unwrap();
    let (mut client, server) = Client::connect(state, &pin).await;
    assert!(matches!(client.login(&key).await, Response::Ok));

    let initial = tail(&mut client, None).await;
    let old_cursor = initial.tail_cursor.unwrap();
    assert_eq!(initial.offset, 0);
    assert_eq!(initial.next_offset, initial.through);
    let first_bytes = page_bytes(&initial);
    assert_eq!(decoded_samples(&first_bytes, FileKind::Wal).len(), 1);

    store.record(&second, &[], &options).unwrap();
    let HistoryResponse::Summary(pending) = client.history(HistoryRequest::Summary).await else {
        panic!("应返回未封存的历史摘要");
    };
    assert_eq!(pending.range, Some((1000, 2001).into()));
    // 旧快照的终点不会随正常追加推进，重新打开尾部才会看到新样本。
    let finished = tail(&mut client, Some(old_cursor)).await;
    assert_eq!(finished.offset, old_cursor.offset);
    assert_eq!(finished.tail_cursor, Some(old_cursor));
    assert!(page_bytes(&finished).is_empty());
    let resume = TailCursor {
        offset: DAY_HEADER_LEN as u64,
        ..old_cursor
    };
    let remaining = tail(&mut client, Some(resume)).await;
    assert_eq!(remaining.offset, resume.offset);
    assert_eq!(remaining.tail_cursor, Some(old_cursor));
    assert_eq!(page_bytes(&remaining), first_bytes[DAY_HEADER_LEN..]);
    let fresh = tail(&mut client, None).await;
    let fresh_cursor = fresh.tail_cursor.unwrap();
    assert_eq!(fresh_cursor.wal_generation, old_cursor.wal_generation);
    assert!(fresh.through > old_cursor.through);
    let fresh_bytes = page_bytes(&fresh);
    assert!(fresh_bytes.starts_with(&first_bytes));
    let expected = [first, second].map(|s| {
        (
            SampleIdentity {
                session_id: s.session.session_id,
                sample_seq: s.frame.sample_seq,
            },
            s.frame.time_ms,
        )
    });
    assert_eq!(decoded_samples(&fresh_bytes, FileKind::Wal), expected);

    store.seal(options.compression_level).unwrap();
    assert_error(
        client
            .history(HistoryRequest::Tail {
                cursor: Some(fresh_cursor),
            })
            .await,
        HistoryErrorCode::TailRestartRequired,
    );
    let restarted = tail(&mut client, None).await;
    assert_ne!(
        restarted.tail_cursor.unwrap().wal_generation,
        fresh_cursor.wal_generation
    );
    assert_eq!(restarted.offset, 0);
    assert_eq!(restarted.next_offset, restarted.through);
    let restarted_bytes = page_bytes(&restarted);
    assert!(decoded_samples(&restarted_bytes, FileKind::Wal).is_empty());

    let HistoryResponse::Summary(summary) = client.history(HistoryRequest::Summary).await else {
        panic!("应返回历史摘要");
    };
    assert!(summary.store_id.is_some());
    assert_eq!(summary.range, pending.range);
    assert_eq!(summary.latest, Some(expected[1].0));
    assert!(summary.disk_bytes > 0);
    let range = (1_000, 2_001).into();
    let HistoryResponse::Days(directory) = client
        .history(HistoryRequest::Days {
            range,
            cursor: None,
        })
        .await
    else {
        panic!("应返回日目录");
    };
    assert!(directory.next.is_none());
    let [DirectoryEntry::Available(day)] = directory.entries.as_slice() else {
        panic!("应只返回一个可用日期：{:?}", directory.entries);
    };
    assert_eq!(day.day, 0);
    assert!(day.data_range.unwrap().intersects(range));
    let read = |after| HistoryRequest::Blocks {
        day: day.day,
        day_id: day.day_id,
        after,
        through: day.published_through,
    };
    assert_error(
        client.history(read(1)).await,
        HistoryErrorCode::InvalidCursor,
    );
    let HistoryResponse::Blocks(page) = client.history(read(0)).await else {
        panic!("应返回已封存的块页");
    };
    assert_eq!(page.offset, 0);
    assert_eq!(page.next_offset, day.published_through);
    assert_eq!(page.through, day.published_through);
    assert!(page.tail_cursor.is_none());
    let bytes = page_bytes(&page);
    let header = DayHeader::decode(&bytes).unwrap();
    assert_eq!((header.utc_day, header.day_id), (day.day, day.day_id));
    assert_eq!(decoded_samples(&bytes, FileKind::Day), expected);
    client.close(server).await;
}

#[tokio::test]
async fn directory_pages_use_one_snapshot_across_retention_changes() {
    use super::{DayEvidence, RetentionSnapshot};

    let dir = TempDir::new();
    let key = SigningKey::from_bytes(&[23; 32]);
    let (_store, state, pin) = fixture(&dir.0, &key);
    let read = state.history.as_ref().unwrap().read.clone();
    read.write().unwrap().set_retention(RetentionSnapshot {
        age_cutoff_day: Some(0),
        capacity_evicted: (0..130)
            .map(|day| DayEvidence {
                utc_day: day,
                day_id: [day as u8; 16],
                data_range: Some((i64::from(day) * 86_400_000, i64::from(day + 1) * 86_400_000)),
                gap_range: None,
            })
            .collect(),
        ..Default::default()
    });
    let (mut client, server) = Client::connect(state, &pin).await;
    assert!(matches!(client.login(&key).await, Response::Ok));
    let range = (0, 130 * 86_400_000_i64).into();
    let HistoryResponse::Days(first) = client
        .history(HistoryRequest::Days {
            range,
            cursor: None,
        })
        .await
    else {
        panic!("应返回日目录首页");
    };
    let cursor = first.next.expect("超过单页上限时应返回游标");
    assert_eq!(cursor.offset as usize, first.entries.len());
    read.write()
        .unwrap()
        .set_retention(RetentionSnapshot::default());
    let next = HistoryRequest::Days {
        range,
        cursor: Some(cursor),
    };
    let HistoryResponse::Days(last) = client.history(next.clone()).await else {
        panic!("应返回日目录末页");
    };
    assert_eq!(last.age_cutoff_day, first.age_cutoff_day);
    assert!(last.next.is_none());
    let days = first
        .entries
        .into_iter()
        .chain(last.entries)
        .map(|entry| match entry {
            DirectoryEntry::Evicted(day) => day.day,
            _ => panic!("应返回已清理日期"),
        });
    assert!(days.eq(0..130));
    assert_error(
        client.history(next).await,
        HistoryErrorCode::DirectoryRestartRequired,
    );
    client.close(server).await;
}

#[tokio::test]
async fn signed_login_requires_a_fresh_challenge_and_settings_write_requires_admin() {
    let dir = TempDir::new();
    let key = SigningKey::from_bytes(&[28; 32]);
    let (_store, state, pin) = fixture(&dir.0, &key);
    let (mut client, server) = Client::connect(state, &pin).await;
    assert_error(
        client.history(HistoryRequest::Summary).await,
        HistoryErrorCode::Unauthorized,
    );
    // 旧版仅签挑战的登录必须被拒绝，失败后也不能复用同一挑战。
    let nonce = client.challenge().await;
    let legacy = signed_login(&key, &nonce);
    assert!(matches!(client.request(legacy).await, Response::Error(_)));
    let replay = signed_login(&key, &login_message(&nonce, &client.transcript));
    assert!(matches!(client.request(replay).await, Response::Error(_)));
    assert!(matches!(
        client.request(Request::ListServices).await,
        Response::Error(_)
    ));
    assert_error(
        client.history(HistoryRequest::Summary).await,
        HistoryErrorCode::Unauthorized,
    );
    assert!(matches!(client.login(&key).await, Response::Ok));
    assert!(
        matches!(client.request(Request::ListServices).await, Response::Services(items) if items.is_empty())
    );
    assert!(matches!(
        client.history(HistoryRequest::Summary).await,
        HistoryResponse::Summary(_)
    ));
    // 已登录但不在历史管理员名单；必须先拒绝权限，不能进入修订检查或配置写入。
    assert_error(
        client
            .history(HistoryRequest::SetSettings {
                expected_revision: SettingsRevision {
                    number: u64::MAX,
                    digest: [0; 32],
                },
                history: EditableHistory {
                    enabled: false,
                    idle_interval_ms: 5_000,
                    min_interval_ms: 250,
                    seal_interval_secs: 300,
                    retention_days: 30,
                    retention_bytes: 0,
                },
            })
            .await,
        HistoryErrorCode::Unauthorized,
    );
    client.close(server).await;
}
