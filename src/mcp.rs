use rmcp::{
    ErrorData, ServerHandler,
    handler::server::wrapper::{Json, Parameters},
    model::{Implementation, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
};
use std::sync::Arc;
use tokio::sync::Semaphore;

use crate::{
    D2CliListReport, D2Config, D2FormatArgs, D2FormatReport, D2McpError, D2RenderArgs,
    D2RenderReport, D2StatusReport, D2ValidateArgs, D2ValidateReport, MAX_CONCURRENCY_CAP,
    d2_status, format_d2, list_d2_layouts, list_d2_themes, max_render_concurrency_from_env,
    render_d2, render_d2_with_config, validate_d2,
};

#[derive(Debug, Clone)]
pub struct D2McpServer {
    max_concurrency: usize,
    render_semaphore: Arc<Semaphore>,
    config_override: Option<Arc<D2Config>>,
}

impl Default for D2McpServer {
    fn default() -> Self {
        Self::new()
    }
}

impl D2McpServer {
    pub fn new() -> Self {
        Self::with_max_concurrency(max_render_concurrency_from_env())
    }

    pub fn with_max_concurrency(max_concurrency: usize) -> Self {
        let permits = max_concurrency.clamp(1, MAX_CONCURRENCY_CAP);
        Self {
            max_concurrency: permits,
            render_semaphore: Arc::new(Semaphore::new(permits)),
            config_override: None,
        }
    }

    pub fn with_config_and_concurrency(config: D2Config, max_concurrency: usize) -> Self {
        let permits = max_concurrency.clamp(1, MAX_CONCURRENCY_CAP);
        Self {
            max_concurrency: permits,
            render_semaphore: Arc::new(Semaphore::new(permits)),
            config_override: Some(Arc::new(config)),
        }
    }

    pub fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }
}

async fn run_blocking<T, F>(task: F) -> Result<T, ErrorData>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, D2McpError> + Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|err| ErrorData::internal_error(format!("d2 worker task failed: {err}"), None))?
        .map_err(error_data)
}

#[tool_router]
impl D2McpServer {
    #[tool(
        name = "d2_status",
        title = "D2 Status",
        description = "Report D2 CLI availability and this MCP server's safety limits. This tool is read-only.",
        annotations(
            title = "D2 Status",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn d2_status(&self) -> Result<Json<D2StatusReport>, ErrorData> {
        run_blocking(|| Ok(d2_status())).await.map(Json)
    }

    #[tool(
        name = "d2_layouts",
        title = "List D2 Layout Engines",
        description = "List layout engines available to the configured D2 CLI. This helps agents choose a valid layout without shell access.",
        annotations(
            title = "List D2 Layout Engines",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn d2_layouts(&self) -> Result<Json<D2CliListReport>, ErrorData> {
        run_blocking(list_d2_layouts).await.map(Json)
    }

    #[tool(
        name = "d2_themes",
        title = "List D2 Themes",
        description = "List themes available to the configured D2 CLI. This helps agents choose a valid theme without shell access.",
        annotations(
            title = "List D2 Themes",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn d2_themes(&self) -> Result<Json<D2CliListReport>, ErrorData> {
        run_blocking(list_d2_themes).await.map(Json)
    }

    #[tool(
        name = "d2_validate",
        title = "Validate D2 Source",
        description = "Validate D2 source text through the official d2 CLI. Invalid diagrams return structured validation status instead of reading arbitrary files.",
        annotations(
            title = "Validate D2 Source",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn d2_validate(
        &self,
        Parameters(args): Parameters<D2ValidateArgs>,
    ) -> Result<Json<D2ValidateReport>, ErrorData> {
        run_blocking(move || validate_d2(args)).await.map(Json)
    }

    #[tool(
        name = "d2_format",
        title = "Format D2 Source",
        description = "Format D2 source text through d2 fmt using a temporary file and return the formatted source. This does not mutate user files.",
        annotations(
            title = "Format D2 Source",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn d2_format(
        &self,
        Parameters(args): Parameters<D2FormatArgs>,
    ) -> Result<Json<D2FormatReport>, ErrorData> {
        run_blocking(move || format_d2(args)).await.map(Json)
    }

    #[tool(
        name = "d2_render",
        title = "Render D2 Diagram",
        description = "Render D2 source text to SVG or PNG through the official d2 CLI. Output files are restricted to D2_MCP_WORKDIR and remote assets are blocked unless explicitly allowed.",
        annotations(
            title = "Render D2 Diagram",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn d2_render(
        &self,
        Parameters(args): Parameters<D2RenderArgs>,
    ) -> Result<Json<D2RenderReport>, ErrorData> {
        let permit = self
            .render_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ErrorData::internal_error("render concurrency limiter closed", None))?;
        let config_override = self.config_override.clone();
        run_blocking(move || {
            let _permit = permit;
            match config_override {
                Some(cfg) => render_d2_with_config(args, &cfg),
                None => render_d2(args),
            }
        })
        .await
        .map(Json)
    }
}

#[tool_handler]
impl ServerHandler for D2McpServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("d2-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions("D2 MCP validates, formats, and renders D2 diagrams through the official d2 CLI. It accepts source text, writes outputs only inside D2_MCP_WORKDIR, blocks remote assets by default, and never runs arbitrary shell commands.")
    }
}

fn error_data(error: D2McpError) -> ErrorData {
    ErrorData::invalid_params(error.to_string(), None)
}
