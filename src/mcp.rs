use std::{io, net::Ipv4Addr, num::NonZeroU16};

use dispatch2::DispatchQueue;
use objc2::{DefinedClass, MainThreadMarker};
use objc2_app_kit::NSApplication;
use rmcp::{
    Json, ServerHandler,
    handler::server::wrapper::Parameters,
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    Delegate,
    alarm::{Alarm, UpdateAlarm, validate_time},
};

pub const DEFAULT_PORT: NonZeroU16 = NonZeroU16::new(7521).unwrap();
pub const PATH: &str = "/mcp";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateAlarm {
    #[schemars(range(min = 0, max = 23))]
    hour: u32,
    #[schemars(range(min = 0, max = 59))]
    minute: u32,
    /// Repeat every day. Defaults to true.
    #[serde(default = "yes")]
    repeats: bool,
    /// Defaults to true.
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AlarmId {
    id: Uuid,
}

#[derive(Serialize, JsonSchema)]
struct AlarmList {
    alarms: Vec<Alarm>,
}

#[derive(Clone)]
struct AlarmTools;

impl AlarmTools {
    // AppKit, the scheduler, and MCP all operate on the same main-thread state.
    async fn on_main<R: Send + 'static>(
        &self,
        cancel: CancellationToken,
        action: impl FnOnce(&Delegate) -> Result<R, String> + Send + 'static,
    ) -> Result<Json<R>, String> {
        let (send, receive) = tokio::sync::oneshot::channel();
        DispatchQueue::main().exec_async(move || {
            if cancel.is_cancelled() || send.is_closed() {
                return;
            }
            let mtm = MainThreadMarker::new().expect("main dispatch queue");
            let result = NSApplication::sharedApplication(mtm)
                .delegate()
                .and_then(|delegate| delegate.downcast::<Delegate>().ok())
                .ok_or_else(|| "Alarm app is unavailable".to_string())
                .and_then(|app| action(&app));
            let _ = send.send(result);
        });
        receive
            .await
            .map_err(|_| "MCP request interrupted")?
            .map(Json)
    }
}

#[tool_router]
impl AlarmTools {
    #[tool(description = "Create an alarm at a local 24-hour time.")]
    async fn create_alarm(
        &self,
        cancel: CancellationToken,
        Parameters(input): Parameters<CreateAlarm>,
    ) -> Result<Json<Alarm>, String> {
        validate_time(input.hour, input.minute)?;
        self.on_main(cancel, move |app| {
            let alarm = Alarm::new(input.hour, input.minute, input.repeats, input.enabled);
            Ok(app.insert_alarm(alarm))
        })
        .await
    }

    #[tool(description = "List all alarms, including disabled alarms, with their full details.")]
    async fn list_alarms(&self, cancel: CancellationToken) -> Result<Json<AlarmList>, String> {
        self.on_main(cancel, |app| {
            Ok(AlarmList {
                alarms: app.ivars().alarms.borrow().clone(),
            })
        })
        .await
    }

    #[tool(description = "Get the full details of one alarm by ID.")]
    async fn get_alarm(
        &self,
        cancel: CancellationToken,
        Parameters(AlarmId { id }): Parameters<AlarmId>,
    ) -> Result<Json<Alarm>, String> {
        self.on_main(cancel, move |app| {
            app.ivars()
                .alarms
                .borrow()
                .iter()
                .find(|a| a.id == id)
                .cloned()
                .ok_or_else(|| "Alarm not found".into())
        })
        .await
    }

    #[tool(description = "Update an alarm by ID. Supply only the fields to change.")]
    async fn update_alarm(
        &self,
        cancel: CancellationToken,
        Parameters(input): Parameters<UpdateAlarm>,
    ) -> Result<Json<Alarm>, String> {
        self.on_main(cancel, move |app| {
            app.change_alarm(input.id, |a| input.apply(a))
        })
        .await
    }

    #[tool(description = "Delete one scheduled alarm by ID and return its details.")]
    async fn delete_alarm(
        &self,
        cancel: CancellationToken,
        Parameters(AlarmId { id }): Parameters<AlarmId>,
    ) -> Result<Json<Alarm>, String> {
        self.on_main(cancel, move |app| app.remove_alarm(id)).await
    }
}

#[tool_handler(name = "NoSleep")]
impl ServerHandler for AlarmTools {}

pub fn start(port: NonZeroU16) -> io::Result<tokio::runtime::Runtime> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let listener = runtime.block_on(tokio::net::TcpListener::bind((
        Ipv4Addr::LOCALHOST,
        port.get(),
    )))?;
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_origins([
            format!("http://127.0.0.1:{port}"),
            format!("http://localhost:{port}"),
        ]);
    let service = StreamableHttpService::<_, NeverSessionManager>::new(
        || Ok(AlarmTools),
        Default::default(),
        config,
    );
    runtime.spawn(
        axum::serve(listener, axum::Router::new().route_service(PATH, service)).into_future(),
    );
    Ok(runtime)
}

#[cfg(test)]
#[path = "../tests/unit/mcp.rs"]
mod tests;
