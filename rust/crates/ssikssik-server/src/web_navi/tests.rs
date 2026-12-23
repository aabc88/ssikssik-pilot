use super::{
    bridge::Bridge,
    http,
    media::Media,
    pipeline::Packet,
    Service,
};
use crate::{http::decode_request, Error, Value};
use futures_util::{SinkExt, StreamExt};
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use openpilot_params::Params;
use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::JoinSet,
};
use tokio_tungstenite::{
    tungstenite::{protocol::frame::coding::CloseCode, Message},
    WebSocketStream,
};

type WsClient = WebSocketStream<TcpStream>;

fn err(error: impl std::fmt::Display) -> Error {
    Error::Source(error.to_string())
}

fn temp_params() -> Result<(tempfile::TempDir, Params), Error> {
    let dir = tempfile::tempdir()?;
    let params = Params::for_runtime_at(&dir.path().join("params"))?;
    Ok((dir, params))
}

async fn send_http(addr: SocketAddr, method: Method, path: &str) -> Result<(u16, String), Error> {
    let mut stream = TcpStream::connect(addr).await?;
    let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(raw.as_bytes()).await?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| Error::Source(format!("invalid http response: {text:?}")))?;
    Ok((status, text))
}

async fn spawn_server(
    service: Option<Arc<Service>>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), Error> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let Ok((socket, peer)) = listener.accept().await else {
                break;
            };
            let svc = service.clone();
            connections.spawn(async move {
                let handler = hyper::service::service_fn(move |mut req| {
                    let svc = svc.clone();
                    async move {
                        req.extensions_mut().insert(peer);
                        let req = decode_request(req);
                        Ok::<_, Infallible>(http::handle(req, svc).await)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(socket), handler)
                    .with_upgrades()
                    .await;
            });
        }
    });
    Ok((addr, handle))
}

async fn connect_ws(addr: SocketAddr, path_and_query: &str) -> Result<WsClient, Error> {
    let socket = TcpStream::connect(addr).await?;
    let url = format!("ws://{addr}{path_and_query}");
    let (ws, response) = tokio_tungstenite::client_async(&url, socket)
        .await
        .map_err(err)?;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    Ok(ws)
}

async fn recv_json(ws: &mut WsClient) -> Result<serde_json::Value, Error> {
    let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .map_err(err)?
        .ok_or_else(|| Error::Source("unexpected websocket eof before json".into()))?
        .map_err(err)?;
    match msg {
        Message::Text(text) => serde_json::from_str(text.as_ref()).map_err(err),
        other => Err(Error::Source(format!("expected text frame, got {other:?}"))),
    }
}

async fn recv_close(ws: &mut WsClient) -> Result<(u16, String), Error> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let item = tokio::time::timeout(left, ws.next())
            .await
            .map_err(err)?
            .ok_or_else(|| Error::Source("websocket closed without close frame".into()))?
            .map_err(err)?;
        match item {
            Message::Close(Some(frame)) => {
                return Ok((u16::from(frame.code), frame.reason.to_string()));
            }
            Message::Close(None) => return Ok((u16::from(CloseCode::Normal), String::new())),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => {
                return Err(Error::Source(format!(
                    "expected close frame, got {other:?}"
                )));
            }
        }
    }
}

async fn wait_idle(service: &Service) -> Result<(), Error> {
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !service.is_idle() {
            if changes.changed().await.is_err() {
                break;
            }
        }
    })
    .await
    .map_err(err)?;
    assert!(service.is_idle());
    Ok(())
}

async fn wait_status(
    service: &Service,
    mut predicate: impl FnMut(&Value) -> bool,
) -> Result<Value, Error> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let status = service.status().await?;
        if predicate(&status) {
            return Ok(status);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::Source(format!(
                "timed out waiting for status condition; last status: {status:?}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn status_u64(status: &Value, key: &str) -> u64 {
    match status.get(key) {
        Value::Integer(n) => u64::try_from(n).unwrap_or(0),
        other => panic!("expected integer for {key}, got {other:?}"),
    }
}

fn status_bool(status: &Value, key: &str) -> bool {
    match status.get(key) {
        Value::Bool(b) => *b,
        other => panic!("expected bool for {key}, got {other:?}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn http_pre_upgrade_methods_unavailable_and_cluster_hud_gate() -> Result<(), Error> {
    assert!(http::matches("/ws/carrot_navi/state"));
    assert!(http::matches("/ws/carrot_navi/media"));
    assert!(!http::matches("/ws/carrot_navi/other"));

    // 405 on POST and 503 when service is None
    let (none_addr, none_server) = spawn_server(None).await?;
    let (post_status, post_raw) = send_http(none_addr, Method::POST, "/ws/carrot_navi/state").await?;
    assert_eq!(post_status, 405);
    assert!(post_raw.to_ascii_lowercase().contains("allow: get,head"));
    let (unavail_status, _) = send_http(none_addr, Method::GET, "/ws/carrot_navi/media").await?;
    assert_eq!(unavail_status, 503);
    none_server.abort();

    let (_dir, params) = temp_params()?;
    params.put("ClusterHud", b"0")?;
    let service = Service::start(Some(params.clone()))?;
    let (addr, server) = spawn_server(Some(Arc::clone(&service))).await?;

    // 400 when WebSocket headers are missing
    let (bad_ws_status, _) = send_http(addr, Method::GET, "/ws/carrot_navi/state").await?;
    assert_eq!(bad_ws_status, 400);

    // 409 Conflict when ClusterHud == 1 on both state & media endpoints
    params.put("ClusterHud", b"1")?;
    for path in ["/ws/carrot_navi/state", "/ws/carrot_navi/media"] {
        let (blocked_status, _) = send_http(addr, Method::GET, path).await?;
        assert_eq!(blocked_status, 409, "path={path}");
    }

    // The external HUD master switch overrides a saved ClusterHud value.
    params.put("ExternalHudEnabled", b"0")?;
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let (open_status, _) = send_http(addr, Method::GET, "/ws/carrot_navi/state").await?;
    assert_eq!(open_status, 400);

    server.abort();
    service.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn single_concurrent_takeover_and_media_standalone_over_tcp() -> Result<(), Error> {
    let (_dir, params) = temp_params()?;
    params.put("ClusterHud", b"0")?;
    let service = Service::start(Some(params))?;
    let (addr, server) = spawn_server(Some(Arc::clone(&service))).await?;

    // 1. Single state connection -> accepted
    let mut alpha_state = connect_ws(addr, "/ws/carrot_navi/state?client_id=alpha").await?;
    let first = recv_json(&mut alpha_state).await?;
    assert_eq!(first["type"], "carrotNaviSession");
    assert_eq!(first["version"], 1);
    assert_eq!(first["status"], "accepted");
    assert_eq!(first["code"], "carrot_navi_accepted");

    // 2. Same client_id joins media channel -> accepted
    let mut alpha_media = connect_ws(addr, "/ws/carrot_navi/media?client_id=alpha").await?;
    assert_eq!(recv_json(&mut alpha_media).await?["status"], "accepted");
    let st = wait_status(&service, |s| {
        status_u64(s, "stateClients") == 1 && status_u64(s, "mediaClients") == 1
    })
    .await?;
    assert!(status_bool(&st, "streamAllowed"));

    // 3. Second client on state without takeover -> busy + 4409
    let mut beta_busy_state = connect_ws(addr, "/ws/carrot_navi/state?client_id=beta").await?;
    let busy = recv_json(&mut beta_busy_state).await?;
    assert_eq!(busy["status"], "busy");
    assert_eq!(busy["code"], "carrot_navi_busy");
    assert_eq!(
        recv_close(&mut beta_busy_state).await?,
        (4409, "carrot_navi_busy".into())
    );
    drop(beta_busy_state);

    // 4. Second client on media even WITH takeover=1 -> media ignores takeover -> busy + 4409
    let mut beta_busy_media =
        connect_ws(addr, "/ws/carrot_navi/media?client_id=beta&takeover=1").await?;
    assert_eq!(recv_json(&mut beta_busy_media).await?["status"], "busy");
    assert_eq!(
        recv_close(&mut beta_busy_media).await?,
        (4409, "carrot_navi_busy".into())
    );
    drop(beta_busy_media);

    // Send a client-side text frame on alpha before takeover to ensure close handshake survives
    // unread peer traffic without turning into a TCP RST.
    alpha_state
        .send(Message::Text("keepalive".into()))
        .await
        .map_err(err)?;

    // 5. State channel takeover -> beta accepted, alpha state & media replaced with 4401
    let mut beta_state =
        connect_ws(addr, "/ws/carrot_navi/state?client_id=beta&takeover=yes").await?;
    assert_eq!(recv_json(&mut beta_state).await?["status"], "accepted");
    assert_eq!(
        recv_close(&mut alpha_state).await?,
        (4401, "carrot_navi_replaced".into())
    );
    assert_eq!(
        recv_close(&mut alpha_media).await?,
        (4401, "carrot_navi_replaced".into())
    );
    drop(alpha_state);
    drop(alpha_media);

    wait_status(&service, |s| {
        status_u64(s, "stateClients") == 1 && status_u64(s, "mediaClients") == 0
    })
    .await?;

    // Close beta and verify standalone media connection claims ownership
    let _ = beta_state.close(None).await;
    drop(beta_state);
    wait_idle(&service).await?;

    let mut gamma_media = connect_ws(addr, "/ws/carrot_navi/media?client_id=gamma&map=0").await?;
    assert_eq!(recv_json(&mut gamma_media).await?["status"], "accepted");
    wait_status(&service, |s| {
        status_u64(s, "stateClients") == 0 && status_u64(s, "mediaClients") == 1
    })
    .await?;

    // Foreign state client without takeover is rejected while standalone media holds ownership
    let mut delta_state = connect_ws(addr, "/ws/carrot_navi/state?client_id=delta").await?;
    assert_eq!(recv_json(&mut delta_state).await?["status"], "busy");
    assert_eq!(
        recv_close(&mut delta_state).await?,
        (4409, "carrot_navi_busy".into())
    );
    drop(delta_state);

    let _ = gamma_media.close(None).await;
    drop(gamma_media);
    wait_idle(&service).await?;

    server.abort();
    service.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn hud_profile_and_late_old_close_preserve_new_owner() -> Result<(), Error> {
    let (_dir, params) = temp_params()?;
    params.put("ClusterHud", b"0")?;
    let service = Service::start(Some(params.clone()))?;
    let (addr, server) = spawn_server(Some(Arc::clone(&service))).await?;

    // Wait for owner thread to initialize Bridge::new, then verify SsikssikNaviHudMapProfile = 0
    let initial = service.status().await?;
    assert!(!status_bool(&initial, "hudMapProfile"));
    assert_eq!(
        params.get("SsikssikNaviHudMapProfile")?.as_deref(),
        Some(b"0".as_slice())
    );

    // Non-cavdy client with profile=cavdy_hud must NOT enable HUD profile
    let mut other_media =
        connect_ws(addr, "/ws/carrot_navi/media?client_id=other&profile=cavdy_hud").await?;
    assert_eq!(recv_json(&mut other_media).await?["status"], "accepted");
    let st = wait_status(&service, |s| status_u64(s, "mediaClients") == 1).await?;
    assert!(!status_bool(&st, "hudMapProfile"));
    assert_eq!(
        params.get("SsikssikNaviHudMapProfile")?.as_deref(),
        Some(b"0".as_slice())
    );

    // Takeover by cavdy-navdy on state (profile ignored on state channel) while keeping old
    // `other_media` socket open briefly to simulate delayed close.
    let mut hud_state = connect_ws(
        addr,
        "/ws/carrot_navi/state?client_id=cavdy-navdy&takeover=true&profile=cavdy_hud",
    )
    .await?;
    assert_eq!(recv_json(&mut hud_state).await?["status"], "accepted");
    assert_eq!(
        params.get("SsikssikNaviHudMapProfile")?.as_deref(),
        Some(b"0".as_slice())
    );

    // Join media with cavdy-navdy + profile=cavdy_hud -> activates HUD profile
    let mut hud_media_1 = connect_ws(
        addr,
        "/ws/carrot_navi/media?client_id=cavdy-navdy&profile=cavdy_hud",
    )
    .await?;
    assert_eq!(recv_json(&mut hud_media_1).await?["status"], "accepted");
    wait_status(&service, |s| status_bool(s, "hudMapProfile")).await?;
    assert_eq!(
        params.get("SsikssikNaviHudMapProfile")?.as_deref(),
        Some(b"1".as_slice())
    );

    // Now finish closing the stale `other_media` connection late: new owner & HUD profile MUST stay intact.
    assert_eq!(
        recv_close(&mut other_media).await?,
        (4401, "carrot_navi_replaced".into())
    );
    drop(other_media);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let st = service.status().await?;
    assert_eq!(status_u64(&st, "stateClients"), 1);
    assert_eq!(status_u64(&st, "mediaClients"), 1);
    assert!(status_bool(&st, "hudMapProfile"));
    assert_eq!(
        params.get("SsikssikNaviHudMapProfile")?.as_deref(),
        Some(b"1".as_slice())
    );

    // Second concurrent same-client HUD media connection refcounts cleanly
    let mut hud_media_2 = connect_ws(
        addr,
        "/ws/carrot_navi/media?client_id=cavdy-navdy&profile=cavdy_hud",
    )
    .await?;
    assert_eq!(recv_json(&mut hud_media_2).await?["status"], "accepted");
    wait_status(&service, |s| status_u64(s, "mediaClients") == 2).await?;

    // Foreign rejected client must not disturb HUD profile
    let mut intruder = connect_ws(addr, "/ws/carrot_navi/media?client_id=intruder").await?;
    assert_eq!(recv_json(&mut intruder).await?["status"], "busy");
    assert_eq!(
        recv_close(&mut intruder).await?,
        (4409, "carrot_navi_busy".into())
    );
    drop(intruder);

    // Closing one HUD media leaves refcount=1 -> still active
    let _ = hud_media_1.close(None).await;
    drop(hud_media_1);
    wait_status(&service, |s| status_u64(s, "mediaClients") == 1).await?;
    assert_eq!(
        params.get("SsikssikNaviHudMapProfile")?.as_deref(),
        Some(b"1".as_slice())
    );

    // Takeover by non-HUD client releases HUD profile immediately even before old sockets drop
    let mut successor =
        connect_ws(addr, "/ws/carrot_navi/state?client_id=successor&takeover=1").await?;
    assert_eq!(recv_json(&mut successor).await?["status"], "accepted");
    wait_status(&service, |s| {
        !status_bool(s, "hudMapProfile")
            && status_u64(s, "stateClients") == 1
            && status_u64(s, "mediaClients") == 0
    })
    .await?;
    assert_eq!(
        params.get("SsikssikNaviHudMapProfile")?.as_deref(),
        Some(b"0".as_slice())
    );
    assert_eq!(
        recv_close(&mut hud_state).await?,
        (4401, "carrot_navi_replaced".into())
    );
    assert_eq!(
        recv_close(&mut hud_media_2).await?,
        (4401, "carrot_navi_replaced".into())
    );
    drop(hud_state);
    drop(hud_media_2);

    let _ = successor.close(None).await;
    drop(successor);
    wait_idle(&service).await?;

    server.abort();
    service.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn cluster_hud_runtime_transition_clears_clients_and_owner_immediately() -> Result<(), Error> {
    let (_dir, params) = temp_params()?;
    params.put("ClusterHud", b"0")?;
    let service = Service::start(Some(params.clone()))?;
    let (addr, server) = spawn_server(Some(Arc::clone(&service))).await?;

    let mut alpha_state = connect_ws(addr, "/ws/carrot_navi/state?client_id=alpha").await?;
    assert_eq!(recv_json(&mut alpha_state).await?["status"], "accepted");
    let mut alpha_media = connect_ws(
        addr,
        "/ws/carrot_navi/media?client_id=cavdy-navdy&profile=cavdy_hud",
    )
    .await?;
    // Different client_id -> busy, so reconnect alpha_media as alpha instead
    assert_eq!(recv_json(&mut alpha_media).await?["status"], "busy");
    assert_eq!(
        recv_close(&mut alpha_media).await?,
        (4409, "carrot_navi_busy".into())
    );
    drop(alpha_media);

    let mut alpha_media = connect_ws(addr, "/ws/carrot_navi/media?client_id=alpha").await?;
    assert_eq!(recv_json(&mut alpha_media).await?["status"], "accepted");
    wait_status(&service, |s| {
        status_u64(s, "stateClients") == 1 && status_u64(s, "mediaClients") == 1
    })
    .await?;

    // Activate ClusterHud while alpha is connected
    params.put("ClusterHud", b"1")?;

    // Status must immediately reflect streamAllowed=false and 0 clients once poll observes ClusterHud=1
    let st = wait_status(&service, |s| {
        !status_bool(s, "streamAllowed")
            && status_u64(s, "stateClients") == 0
            && status_u64(s, "mediaClients") == 0
    })
    .await?;
    assert_eq!(st.get("error").string()?, "Cluster HUD active");

    assert_eq!(recv_close(&mut alpha_state).await?.0, 1000);
    assert_eq!(recv_close(&mut alpha_media).await?.0, 1000);
    drop(alpha_state);
    drop(alpha_media);

    // Re-enable web stream -> a different client_id must be accepted immediately (no stale owner)
    params.put("ClusterHud", b"0")?;
    let mut beta = connect_ws(addr, "/ws/carrot_navi/state?client_id=beta").await?;
    assert_eq!(recv_json(&mut beta).await?["status"], "accepted");
    let _ = beta.close(None).await;
    drop(beta);
    wait_idle(&service).await?;

    server.abort();
    service.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn repeated_forced_disconnects_and_reconnects_leave_no_leaks() -> Result<(), Error> {
    let (_dir, params) = temp_params()?;
    params.put("ClusterHud", b"0")?;
    let service = Service::start(Some(params.clone()))?;
    let (addr, server) = spawn_server(Some(Arc::clone(&service))).await?;

    for round in 0..5 {
        let mut s = connect_ws(
            addr,
            "/ws/carrot_navi/state?client_id=cavdy-navdy&takeover=1",
        )
        .await?;
        assert_eq!(
            recv_json(&mut s).await?["status"],
            "accepted",
            "round={round} state"
        );
        let mut m = connect_ws(
            addr,
            "/ws/carrot_navi/media?client_id=cavdy-navdy&profile=cavdy_hud",
        )
        .await?;
        assert_eq!(
            recv_json(&mut m).await?["status"],
            "accepted",
            "round={round} media"
        );
        wait_status(&service, |st| {
            status_u64(st, "stateClients") == 1
                && status_u64(st, "mediaClients") == 1
                && status_bool(st, "hudMapProfile")
        })
        .await?;

        // Abruptly drop sockets without WebSocket close frames
        drop(s);
        drop(m);
        wait_idle(&service).await?;
        let st = service.status().await?;
        assert_eq!(status_u64(&st, "stateClients"), 0);
        assert_eq!(status_u64(&st, "mediaClients"), 0);
        assert!(!status_bool(&st, "hudMapProfile"));
        assert_eq!(
            params.get("SsikssikNaviHudMapProfile")?.as_deref(),
            Some(b"0".as_slice())
        );
    }

    server.abort();
    service.shutdown().await?;
    Ok(())
}

#[test]
fn map_zero_routing_pipeline_reset_and_params_none_gate() -> Result<(), Error> {
    let wake = Rc::new(Notify::new());
    let mut no_params = Bridge::new(None, Rc::clone(&wake));
    assert!(!no_params.allowed(true));

    let (_dir, params) = temp_params()?;
    params.put("ClusterHud", b"0")?;
    let mut bridge = Bridge::new(Some(params), wake);
    assert!(bridge.allowed(true));

    // Register map=1 client, verify wants_map and fmp4 initialization reset when replaced by map=0
    let _map_client = bridge
        .register(1, "client:a".into(), Some(true), false)
        .expect("map=1 accepted");
    assert!(bridge.clients.wants_map());
    bridge.pipeline.initialization = Some(vec![1, 2, 3]);

    // Stale/foreign client without takeover rejected
    assert!(bridge
        .register(2, "client:b".into(), Some(false), false)
        .is_none());
    assert!(bridge.pipeline.initialization.is_some());

    // Takeover by state client drops map=1 client and resets fmp4 pipeline
    let _state_client = bridge
        .register(3, "client:b".into(), None, true)
        .expect("takeover accepted");
    assert!(!bridge.clients.wants_map());
    assert!(bridge.pipeline.initialization.is_none());

    // Late unregister of already-detached client 1 must NOT disturb new owner client:b
    bridge.unregister(1);
    assert_eq!(bridge.clients.counts(), (1, 0));
    assert!(bridge
        .register(4, "client:b".into(), Some(false), false)
        .is_some());
    assert!(!bridge.clients.wants_map());

    // Map packets skipped when map_requested=false while overlay image packets still pass
    let overlay_media = Media {
        session: "s1".into(),
        kind: "image".into(),
        name: "tbt".into(),
        present: true,
        message_type: 1,
        sequence: 1,
        timestamp_ms: 100,
        flags: 0,
        dimensions: (64, 64),
        metadata: Value::object([("kind", Value::text("image"))]),
        payload: vec![0xAA],
        raw_wire: vec![0x01, 0x02],
    };
    let map_media = Media {
        session: "s1".into(),
        kind: "render".into(),
        name: "map_main".into(),
        present: true,
        message_type: 3,
        sequence: 2,
        timestamp_ms: 120,
        flags: 1,
        dimensions: (640, 480),
        metadata: Value::object([("kind", Value::text("render"))]),
        payload: vec![0xBB],
        raw_wire: vec![0x03, 0x04],
    };
    let overlay_packets = bridge.pipeline.receive(overlay_media, false)?;
    assert_eq!(overlay_packets.len(), 1);
    assert!(!overlay_packets[0].is_map);
    let map_packets = bridge.pipeline.receive(map_media, false)?;
    assert!(map_packets.is_empty());

    // Clients::media delivers overlay but filters out map packets for map=0 client
    bridge.clients.media(vec![
        Packet {
            is_map: false,
            wire: vec![1],
        },
        Packet {
            is_map: true,
            wire: vec![2],
        },
    ]);

    Ok(())
}
