use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, error, info};
use zbus::zvariant::{OwnedObjectPath, Value};
use zbus::Connection;

pub struct CapturedFrame {
    pub data: Vec<u8>,
    #[allow(dead_code)]
    pub width: u32,
    #[allow(dead_code)]
    pub height: u32,
    #[allow(dead_code)]
    pub stride: u32,
    #[allow(dead_code)]
    pub pts: u64,
}

pub struct ScreenCapture {
    pub rx: mpsc::Receiver<CapturedFrame>,
    stop: Arc<AtomicBool>,
}

impl ScreenCapture {
    pub async fn new() -> anyhow::Result<Self> {
        let (_, rx) = mpsc::channel::<CapturedFrame>(4);
        Ok(Self {
            rx,
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    pub async fn start_capture(&mut self) -> anyhow::Result<()> {
        let conn = Connection::session().await?;
        let dest = "org.freedesktop.portal.Desktop";
        let path = "/org/freedesktop/portal/desktop";
        let iface = "org.freedesktop.portal.ScreenCast";

        let session_handle = self.create_session(&conn, dest, path, iface).await?;
        self.select_sources(&conn, dest, path, iface, &session_handle)
            .await?;
        let node_id = self
            .start_capture_session(&conn, dest, path, iface, &session_handle)
            .await?;
        let fd = self
            .open_pipewire_remote(&conn, dest, path, iface, &session_handle)
            .await?;

        let stop_pw = self.stop.clone();
        let (tx, rx) = mpsc::channel::<CapturedFrame>(4);
        self.rx = rx;

        std::thread::spawn(move || {
            if let Err(e) = run_pipewire_stream(fd, node_id, stop_pw, tx) {
                error!("PipeWire stream: {e}");
            }
        });

        Ok(())
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    async fn create_session(
        &self, conn: &Connection, dest: &str, path: &str, iface: &str,
    ) -> anyhow::Result<String> {
        info!("Creating ScreenCast session...");
        let msg = conn
            .call_method(
                Some(dest),
                path,
                Some(iface),
                "CreateSession",
                &(HashMap::<&str, Value>::new(),),
            )
            .await?;
        let request_path: OwnedObjectPath = msg.body().deserialize()?;
        let result = self.await_response(conn, &request_path).await?;
        let session_handle = parse_session_handle(&result);
        info!("Session created: {session_handle}");
        Ok(session_handle)
    }

    async fn select_sources(
        &self, conn: &Connection, dest: &str, path: &str, iface: &str, session: &str,
    ) -> anyhow::Result<()> {
        info!("Selecting monitor source (cursor hidden)...");
        let mut opts = HashMap::new();
        opts.insert("types", Value::U32(1)); // MONITOR
        opts.insert("cursor_mode", Value::U32(1)); // HIDDEN

        let msg = conn
            .call_method(
                Some(dest),
                path,
                Some(iface),
                "SelectSources",
                &(session, opts),
            )
            .await?;
        let request_path: OwnedObjectPath = msg.body().deserialize()?;
        self.await_response(conn, &request_path).await?;
        info!("Sources selected");
        Ok(())
    }

    async fn start_capture_session(
        &self, conn: &Connection, dest: &str, path: &str, iface: &str, session: &str,
    ) -> anyhow::Result<u32> {
        info!("Starting capture session...");
        let msg = conn
            .call_method(
                Some(dest),
                path,
                Some(iface),
                "Start",
                &(session, "", HashMap::<&str, Value>::new()),
            )
            .await?;
        let request_path: OwnedObjectPath = msg.body().deserialize()?;
        let result = self.await_response(conn, &request_path).await?;
        let node_id = parse_node_id(&result);
        info!("Stream node ID: {node_id}");
        Ok(node_id)
    }

    async fn open_pipewire_remote(
        &self, conn: &Connection, dest: &str, path: &str, iface: &str, session: &str,
    ) -> anyhow::Result<OwnedFd> {
        info!("Opening PipeWire remote...");
        let msg = conn
            .call_method(
                Some(dest),
                path,
                Some(iface),
                "OpenPipeWireRemote",
                &(session, HashMap::<&str, Value>::new()),
            )
            .await?;
        let body = msg.body();
        let fd: zvariant::Fd = body.deserialize()?;
        let owned: OwnedFd = fd.try_into()?;
        info!("PipeWire fd obtained");
        Ok(owned)
    }

    async fn await_response(
        &self, conn: &Connection, request_path: &OwnedObjectPath,
    ) -> anyhow::Result<String> {
        use futures_util::StreamExt;
        use zbus::message::Type;
        use zbus::MatchRule;
        use zbus::MessageStream;

        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .path(request_path)?
            .interface("org.freedesktop.portal.Request")?
            .member("Response")?
            .build();

        let mut stream = MessageStream::for_match_rule(rule, conn, None).await?;

        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while let Some(msg) = stream.next().await {
                let msg = msg?;
                let body = msg.body();
                let (code, results): (u32, HashMap<String, Value>) = body.deserialize()?;
                if code != 0 {
                    anyhow::bail!("Portal request failed (code {code})");
                }
                return Ok(format!("{results:?}"));
            }
            anyhow::bail!("Signal stream ended")
        })
        .await?
    }
}

fn parse_session_handle(response: &str) -> String {
    if let Some(pos) = response.find("session_handle: ") {
        let rest = &response[pos + 16..];
        let end = rest
            .find(|c: char| c == ',' || c == '}' || c == '"' || c == ')')
            .unwrap_or(rest.len());
        let handle = rest[..end].trim().trim_matches('"').to_string();
        if !handle.is_empty() && handle.starts_with('/') {
            return handle;
        }
    }
    "/org/freedesktop/portal/desktop/session/1".to_string()
}

fn parse_node_id(response: &str) -> u32 {
    if let Some(pos) = response.find("pipewire:node_id:") {
        let rest = &response[pos + 15..];
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return num.parse().unwrap_or(0);
    }
    if let Some(pos) = response.find("pipewire:") {
        let rest = &response[pos + 9..];
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return num.parse().unwrap_or(0);
    }
    0
}

fn run_pipewire_stream(
    fd: OwnedFd,
    node_id: u32,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<CapturedFrame>,
) -> anyhow::Result<()> {
    use pipewire::context::ContextBox;
    use pipewire::main_loop::MainLoopBox;
    use pipewire::properties::PropertiesBox;
    use pipewire::spa::utils::Direction;
    use pipewire::stream::StreamFlags;

    let mainloop = MainLoopBox::new(None)?;
    let context = ContextBox::new(mainloop.loop_(), None)?;
    let core = context.connect_fd(fd, None)?;

    let props = PropertiesBox::new();
    let stream = pipewire::stream::StreamBox::new(&*core, "kde-tablet-capture", props)?;

    let stop_next = stop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .process(move |s, _| {
            if stop_next.load(Ordering::SeqCst) {
                return;
            }
            if let Some(mut buf) = s.dequeue_buffer() {
                for data in buf.datas_mut() {
                    let size = data.chunk().size() as usize;
                    let stride = data.chunk().stride() as u32;
                    if size > 0 {
                        if let Some(slice) = data.data() {
                            let pts = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_micros() as u64;
                            let frame = CapturedFrame {
                                data: slice[..size].to_vec(),
                                width: 1920,
                                height: 1080,
                                stride,
                                pts,
                            };
                            if tx.try_send(frame).is_err() {
                                debug!("Capture channel full, dropping frame");
                            }
                        }
                    }
                }
            }
        })
        .register()?;

    stream.connect(
        Direction::Input,
        Some(node_id),
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut [],
    )?;

    info!("PipeWire streaming on node {node_id}");

    while !stop.load(Ordering::SeqCst) {
        mainloop.run();
    }

    info!("PipeWire stream stopped");
    Ok(())
}
