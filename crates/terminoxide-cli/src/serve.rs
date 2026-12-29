use std::net::SocketAddr;

use axum::Router;
use terminoxide_index_engine::ActiveIndex;
use tokio::{net::TcpListener, sync::watch};

use crate::ServerError;

pub async fn run(
    engine: ActiveIndex,
    rest_addr: Option<SocketAddr>,
    grpc_addr: Option<SocketAddr>,
    admin: Option<(SocketAddr, Router)>,
) -> Result<(), ServerError> {
    // Bind all sockets before serving, so a failed bind cannot leave a partial server.
    let rest_listener = bind(rest_addr).await?;
    let grpc_listener = bind(grpc_addr).await?;
    let admin_listener = bind(admin.as_ref().map(|(address, _)| *address)).await?;
    if let Some(listener) = &rest_listener {
        println!("REST listening on http://{}", listener.local_addr()?);
    }
    if let Some(listener) = &grpc_listener {
        println!("gRPC listening on http://{}", listener.local_addr()?);
    }
    if let Some(listener) = &admin_listener {
        println!("Admin listening on http://{}", listener.local_addr()?);
    }

    let (stop, rest_stop) = watch::channel(false);
    let grpc_stop = stop.subscribe();
    let admin_stop = stop.subscribe();
    let rest_engine = engine.clone();
    let rest = async move {
        if let Some(listener) = rest_listener {
            terminoxide_transport_rest::serve(listener, rest_engine, stopped(rest_stop)).await?;
        }
        Ok::<(), ServerError>(())
    };
    let grpc = async move {
        if let Some(listener) = grpc_listener {
            terminoxide_transport_grpc::serve(listener, engine, stopped(grpc_stop)).await?;
        }
        Ok::<(), ServerError>(())
    };
    let admin = async move {
        if let (Some(listener), Some((_, routes))) = (admin_listener, admin) {
            axum::serve(listener, routes)
                .with_graceful_shutdown(stopped(admin_stop))
                .await?;
        }
        Ok::<(), ServerError>(())
    };
    let servers = async { tokio::try_join!(rest, grpc, admin).map(|_| ()) };
    tokio::pin!(servers);

    tokio::select! {
        result = &mut servers => result,
        signal = tokio::signal::ctrl_c() => {
            signal?;
            stop.send_replace(true);
            servers.await
        }
    }
}

async fn bind(address: Option<SocketAddr>) -> Result<Option<TcpListener>, ServerError> {
    if let Some(address) = address {
        let listener = TcpListener::bind(address).await.map_err(|error| {
            std::io::Error::new(error.kind(), format!("could not bind {address}: {error}"))
        })?;
        return Ok(Some(listener));
    }

    Ok(None)
}

async fn stopped(mut receiver: watch::Receiver<bool>) {
    let _ = receiver.wait_for(|stop| *stop).await;
}
