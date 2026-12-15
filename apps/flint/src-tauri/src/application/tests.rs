use super::*;
use anyhow::Result;
use flint_backend::store::Store;
use flint_contracts::config::{RuntimeEndpoints, StateDir};
use std::{net::Ipv4Addr, path::Path};

fn application(directory: &Path) -> Application {
    Application {
        config: Config {
            bridge_listen: (Ipv4Addr::LOCALHOST, 0).into(),
            allow_bridge_port_fallback: false,
            timeout: std::time::Duration::from_secs(5),
            state: StateDir::new(directory.into()),
        },
    }
}

fn publish_control(api: &Application, port: u16) -> Result<()> {
    api.config.state.runtime().publish_endpoints(RuntimeEndpoints {
        control: port,
        bridge: 1,
    })?;
    Ok(())
}

#[tokio::test]
async fn execution_wait_outlives_control_deadline() -> Result<()> {
    use flint_contracts::protocol::{envelope, envelope::Payload, framed, read_envelope};
    use futures_util::SinkExt;
    use std::time::Duration;

    let directory = tempfile::tempdir()?;
    let api = application(directory.path());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    publish_control(&api, listener.local_addr()?.port())?;
    let (finish, released) = tokio::sync::oneshot::channel();
    let (received, request_received) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut wire = framed(listener.accept().await?.0);
        let request = read_envelope(&mut wire).await?;
        assert!(matches!(request.payload, Some(Payload::ExecuteRequest(_))));
        received.send(()).unwrap();
        released.await?;
        wire.send(envelope(
            request.request_id,
            Payload::ExecuteResponse(ExecuteResponse {
                execution_id: "0001".into(),
                status: ExecutionStatus::Succeeded as i32,
                ..Default::default()
            }),
        ))
        .await?;
        Ok::<_, anyhow::Error>(())
    });
    let waiting = tokio::spawn(async move { api.execute(ExecuteRequest::default()).await });
    request_received.await?;
    tokio::time::pause();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(6)).await;
    tokio::task::yield_now().await;
    assert!(
        !waiting.is_finished(),
        "the control deadline must not end the execution's wait"
    );
    tokio::time::resume();
    finish.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), waiting).await??;
    assert_eq!(result?.status(), ExecutionStatus::Succeeded);
    peer.await??;
    Ok(())
}

#[test]
fn offline_queries_do_not_start_backend() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let api = application(directory.path());
    tokio::runtime::Runtime::new()?.block_on(async {
        let snapshot = api.snapshot().await?;
        assert!(snapshot.backend.is_none());
        assert!(snapshot.apps.is_empty());
        assert!(
            api.apps(None, None)
                .await
                .unwrap_err()
                .is(FailureCode::BackendUnavailable)
        );
        Ok::<_, anyhow::Error>(())
    })?;
    assert!(!directory.path().join("runtime").exists());
    assert!(!directory.path().join("workflows").exists());
    Ok(())
}

#[test]
fn snapshot_preserves_query_errors_when_backend_disappears() -> Result<()> {
    use flint_contracts::protocol::{envelope, envelope::Payload, framed, read_envelope};
    use futures_util::SinkExt;

    tokio::runtime::Runtime::new()?.block_on(async {
        let rejected = Failure::new(FailureCode::BackendStopping);
        for (reply, expected) in [
            (None, None),
            (Some(Payload::Failure(rejected.clone())), Some(rejected.code.clone())),
        ] {
            let directory = tempfile::tempdir()?;
            let api = application(directory.path());
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
            publish_control(&api, listener.local_addr()?.port())?;
            let peer = async {
                let mut ping = framed(listener.accept().await?.0);
                let request = read_envelope(&mut ping).await?;
                assert!(matches!(request.payload, Some(Payload::PingRequest(_))));
                ping.send(envelope(
                    request.request_id,
                    Payload::PingResponse(PingResponse::default()),
                ))
                .await?;
                let mut query = framed(listener.accept().await?.0);
                let request = read_envelope(&mut query).await?;
                assert!(matches!(request.payload, Some(Payload::ListAppsRequest(_))));
                // The backend is gone before the query's outcome reaches the client.
                drop(listener);
                if let Some(reply) = reply {
                    query.send(envelope(request.request_id, reply)).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let (peer, snapshot) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(peer, api.snapshot())
            })
            .await?;
            peer?;
            match (expected, snapshot) {
                (None, Ok(snapshot)) => {
                    assert!(snapshot.backend.is_none());
                    assert!(snapshot.apps.is_empty());
                }
                (Some(code), Err(failure)) => assert_eq!(failure.code, code),
                _ => panic!("snapshot must recover only a lost backend connection"),
            }
        }
        Ok::<_, anyhow::Error>(())
    })
}

#[test]
fn workflow_queries_return_records_and_respect_execution_view() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(directory.path().join("workflows"))?;
    let workflow = store.create("API 场景".into(), "protocol queries".into())?;
    let code = "print('details')";
    let execution = store.append(&workflow, "query-host", code.into(), "capture".into())?;
    store.update(&workflow, &execution, |entry| {
        entry.set_status(ExecutionStatus::Succeeded);
    })?;
    drop(store);
    let api = application(directory.path());
    tokio::runtime::Runtime::new()?.block_on(async {
        let backend = flint_backend::Backend::bind(api.config.clone()).await?;
        let server = tokio::spawn(backend.run());
        let full = api
            .execution(workflow.clone(), execution.clone(), ExecutionView::Full)
            .await?;
        assert_eq!(full.code.as_deref(), Some(code));
        let summary = api
            .execution(workflow.clone(), execution.clone(), ExecutionView::Summary)
            .await?;
        assert!(summary.code.is_none());
        assert_eq!(summary.execution_id, execution);
        let details = api.workflow(workflow).await?;
        assert_eq!(details.execs, vec![full]);
        api.stop_backend().await?;
        server.await??;
        assert_eq!(api.config.state.runtime().endpoints()?, None);
        Ok::<_, anyhow::Error>(())
    })?;
    Ok(())
}

#[tokio::test]
async fn occupied_bridge_port_falls_back_and_publishes_actual_port() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let occupied = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let occupied_port = occupied.local_addr()?.port();
    let api = Application {
        config: Config {
            bridge_listen: (Ipv4Addr::LOCALHOST, occupied_port).into(),
            allow_bridge_port_fallback: true,
            timeout: std::time::Duration::from_secs(5),
            state: StateDir::new(directory.path().into()),
        },
    };
    let backend = flint_backend::Backend::bind(api.config.clone()).await?;
    let published = api.config.state.runtime().endpoints()?.expect("published endpoints");
    assert_ne!(published.bridge, occupied_port);
    let server = tokio::spawn(backend.run());
    let status = api.backend_status().await?.expect("running backend");
    assert_eq!(status.bridge_port, u32::from(published.bridge));
    api.stop_backend().await?;
    server.await??;
    assert_eq!(api.config.state.runtime().endpoints()?, None);
    drop(occupied);
    Ok(())
}
