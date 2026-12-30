use std::net::SocketAddr;

use axum::Router;
use axum::extract::Request;
use axum::http::{Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use speichr_embedded_resources::embedded_static_handler;
use speichr_settings::Settings;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{Instrument, error, error_span, info, warn};

use crate::metrics::{self, Endpoint};
use crate::tasks::Tasks;
use crate::{
    AppState, Error, access, admin_api, api, budget, cache, gc, health, login, statistics, ui_api,
};

/// How often expired sessions are deleted.
const SESSION_CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_mins(5);

/// The routes of the server. Unknown paths below `/api` are 404 for every
/// method, because API clients do not expect the UI's HTML. Other paths that no
/// route answers belong to the embedded UI.
pub fn router(state: AppState) -> Router {
    cache::routes()
        .merge(health::routes())
        .merge(api::routes())
        .merge(ui_api::routes(&state))
        .merge(admin_api::routes(&state))
        .merge(login::routes())
        .merge(metrics::main_port_routes())
        .fallback(fallback)
        .layer(middleware::from_fn(request_span))
        .with_state(state)
}

/// Runs the request inside a span with its method and URI, so that every log line of a
/// failed request says which request it was.
async fn request_span(request: Request, next: Next) -> Response {
    // An error span stays on at every log level, so warnings and errors always carry it
    // The callback's query holds the code and the state of a login
    let uri = request.uri();
    let shown = if uri.path().starts_with("/auth/") {
        uri.path().to_string()
    } else {
        uri.to_string()
    };
    let span = error_span!("request", method = %request.method(), uri = %shown);
    next.run(request).instrument(span).await
}

pub(crate) async fn fallback(method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method == Method::GET || method == Method::HEAD {
        return embedded_static_handler(uri).await;
    }
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, HEAD")],
    )
        .into_response()
}

/// Serves until SIGTERM or SIGINT, then finishes the running requests. The metrics listener, if
/// `metrics.address` is set, stops with it.
pub async fn serve(settings: &Settings) -> Result<(), Error> {
    let state = AppState::from_settings(settings).await?;
    let address = SocketAddr::new(settings.local.address, settings.local.port.0);
    let listener = TcpListener::bind(address)
        .await
        .map_err(|source| Error::Bind { address, source })?;
    let metrics_listener = bind_metrics(&state).await?;
    let shutdown = shutdown_signal()?;
    let tasks = start_background_tasks(&state);
    metrics::refresh_stored(&state).await;
    // The bound address differs from the configured one for port 0
    let address = listener
        .local_addr()
        .map_err(|source| Error::Bind { address, source })?;
    let (stop, stopped) = watch::channel(false);
    let metrics_server = metrics_listener.map(|bound| serve_metrics(&state, bound, stopped));
    info!(%address, "listening");
    let served = axum::serve(listener, router(state.clone()))
        .with_graceful_shutdown(async move {
            shutdown.await;
            // Nobody listens when there is no metrics listener
            let _ = stop.send(true);
        })
        .await
        .map_err(Error::Serve);
    let served = match metrics_server {
        Some((metrics_server, address)) => {
            served.and(metrics_server.await.unwrap_or_else(|error| {
                Err(Error::ServeMetrics {
                    address,
                    source: std::io::Error::other(error),
                })
            }))
        }
        None => served,
    };
    tasks.stop().await;
    flush_at_shutdown(&state).await;
    served
}

/// The listener of `metrics.address`, if the metrics have an address of their own.
async fn bind_metrics(state: &AppState) -> Result<Option<(TcpListener, SocketAddr)>, Error> {
    let Endpoint::Separate(address) = state.metrics_endpoint() else {
        return Ok(None);
    };
    let listener = TcpListener::bind(address)
        .await
        .map_err(|source| Error::Bind { address, source })?;
    let bound = listener
        .local_addr()
        .map_err(|source| Error::Bind { address, source })?;
    info!(address = %bound, "serving the metrics");
    Ok(Some((listener, bound)))
}

fn serve_metrics(
    state: &AppState,
    (listener, address): (TcpListener, SocketAddr),
    mut stopped: watch::Receiver<bool>,
) -> (JoinHandle<Result<(), Error>>, SocketAddr) {
    let app = metrics::separate_router(state.clone());
    let handle = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                // A closed channel means the main server is gone, which also ends this one
                let _ = stopped.wait_for(|stop| *stop).await;
            })
            .await
            .map_err(|source| {
                let error = Error::ServeMetrics { address, source };
                error!(%error, "the metrics listener ended");
                error
            })
    });
    (handle, address)
}

/// The jobs that run beside the requests: writing the access times and the statistics, the
/// budget check and the garbage collection.
fn start_background_tasks(state: &AppState) -> Tasks {
    let mut tasks = Tasks::new();
    let flushing = state.clone();
    tasks.every(
        "access and statistics flush",
        state.budget().access_flush_interval,
        move || {
            let state = flushing.clone();
            async move {
                if let Err(error) = access::flush(&state).await {
                    warn!(%error, "cannot write the access times; they stay for the next flush");
                }
                if let Err(error) = statistics::flush(&state).await {
                    warn!(%error, "cannot write the statistics; the next flush writes them");
                }
            }
        },
    );
    let cleaning = state.clone();
    tasks.every(
        "expired session cleanup",
        SESSION_CLEANUP_INTERVAL,
        move || {
            let state = cleaning.clone();
            async move {
                match login::delete_expired(&state).await {
                    Ok(removed) if removed > 0 => info!(removed, "deleted expired sessions"),
                    Ok(_) => {}
                    Err(error) => {
                        warn!(%error, "cannot delete expired sessions; the next run tries again");
                    }
                }
            }
        },
    );
    let checking = state.clone();
    tasks.every("budget check", state.budget().check_interval, move || {
        let state = checking.clone();
        async move {
            if let Err(error) = budget::evict_once(&state).await {
                error!(%error, "cannot check the size budgets; the next check tries again");
            }
        }
    });
    if state.gc().enabled {
        let collecting = state.clone();
        tasks.every("garbage collection", state.gc().interval, move || {
            let state = collecting.clone();
            async move {
                if let Err(error) = gc::run_once(&state, gc::Mode::Delete).await {
                    error!(%error, "cannot collect garbage; the next run tries again");
                }
            }
        });
    }
    tasks
}

async fn flush_at_shutdown(state: &AppState) {
    if let Err(error) = access::flush(state).await {
        error!(%error, "cannot write the access times at shutdown; the last accesses are lost");
    }
    if let Err(error) = statistics::flush(state).await {
        error!(%error, "cannot write the statistics at shutdown; what was counted since the last flush is lost");
    }
}

fn shutdown_signal() -> Result<impl Future<Output = ()>, Error> {
    let mut terminate = signal(SignalKind::terminate()).map_err(Error::Signals)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(Error::Signals)?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        info!("shutting down");
    })
}
