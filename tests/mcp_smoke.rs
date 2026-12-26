use d2_mcp::D2McpServer;
use rmcp::{
    ClientHandler,
    model::{CallToolRequestParams, ClientInfo},
    service::ServiceExt,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

#[derive(Debug, Clone, Default)]
struct SmokeClient;

impl ClientHandler for SmokeClient {
    fn get_info(&self) -> ClientInfo {
        ClientInfo::default()
    }
}

#[tokio::test]
async fn d2_mcp_surface_smoke() -> anyhow::Result<()> {
    if std::process::Command::new("d2")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipping d2 MCP smoke because d2 binary is not installed");
        return Ok(());
    }

    let output_dir = Path::new(".d2-mcp-test");
    if output_dir.exists() {
        fs::remove_dir_all(output_dir)?;
    }

    let (server_transport, client_transport) = tokio::io::duplex(256 * 1024);
    let server_handle = tokio::spawn(async move {
        D2McpServer::new()
            .serve(server_transport)
            .await?
            .waiting()
            .await?;
        anyhow::Ok(())
    });

    let client = SmokeClient.serve(client_transport).await?;
    let tools = client.list_tools(Default::default()).await?;
    let tool_names: Vec<_> = tools.tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(tool_names.len(), 6);
    assert!(tool_names.contains(&"d2_status"));
    assert!(tool_names.contains(&"d2_layouts"));
    assert!(tool_names.contains(&"d2_themes"));
    assert!(tool_names.contains(&"d2_validate"));
    assert!(tool_names.contains(&"d2_format"));
    assert!(tool_names.contains(&"d2_render"));

    for tool in &tools.tools {
        assert!(
            tool.output_schema.is_some(),
            "{} must expose outputSchema",
            tool.name
        );
    }

    let status = client
        .call_tool(CallToolRequestParams::new("d2_status"))
        .await?;
    assert_eq!(status.is_error, Some(false));
    let status_body = structured(&status);
    assert_eq!(status_body["status"], "ready");
    assert_eq!(status_body["reads_arbitrary_files"], false);
    assert_eq!(status_body["writes_outside_workdir"], false);

    let layouts = client
        .call_tool(CallToolRequestParams::new("d2_layouts"))
        .await?;
    assert_eq!(layouts.is_error, Some(false));
    assert!(
        structured(&layouts)["items_text"]
            .as_str()
            .unwrap_or_default()
            .contains("dagre")
    );

    let themes = client
        .call_tool(CallToolRequestParams::new("d2_themes"))
        .await?;
    assert_eq!(themes.is_error, Some(false));
    assert!(
        structured(&themes)["items_text"]
            .as_str()
            .unwrap_or_default()
            .contains("Neutral Default")
    );

    let render = client
        .call_tool(
            CallToolRequestParams::new("d2_render").with_arguments(arguments(json!({
                "source": "client -> d2_mcp -> svg",
                "format": "svg",
                "output_path": ".d2-mcp-test/smoke.svg",
                "overwrite": true,
                "inline_svg": true
            }))),
        )
        .await?;
    assert_eq!(render.is_error, Some(false));
    let render_body = structured(&render);
    assert_eq!(render_body["status"], "rendered");
    assert_eq!(render_body["format"], "svg");
    assert_eq!(render_body["output_path"], ".d2-mcp-test/smoke.svg");
    assert!(render_body["output_bytes"].as_i64().unwrap_or_default() > 1000);
    assert!(
        render_body["inline_svg"]
            .as_str()
            .unwrap_or_default()
            .contains("<svg")
    );
    assert!(output_dir.join("smoke.svg").is_file());

    let escaped = client
        .call_tool(
            CallToolRequestParams::new("d2_render").with_arguments(arguments(json!({
                "source": "a -> b",
                "format": "svg",
                "output_path": "../escape.svg"
            }))),
        )
        .await;
    assert!(escaped.is_err());

    client.cancel().await?;
    server_handle.await??;
    fs::remove_dir_all(output_dir)?;
    Ok(())
}

fn arguments(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().expect("arguments object").clone()
}

fn structured(result: &rmcp::model::CallToolResult) -> &Value {
    result
        .structured_content
        .as_ref()
        .expect("structured tool response")
}

#[cfg(unix)]
#[tokio::test]
async fn d2_render_enforces_concurrency_semaphore_and_does_not_block_tokio() -> anyhow::Result<()> {
    use d2_mcp::D2Config;
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir()?;
    let workdir = root.path().join("work");
    let active_dir = root.path().join("active");
    let lock_dir = root.path().join("count.lock");
    let peak_file = root.path().join("peak.txt");
    fs::create_dir_all(&workdir)?;
    fs::create_dir_all(&active_dir)?;

    // Slow fake d2 script tracks concurrent in-flight invocations with atomic mkdir lock
    let fake_d2 = root.path().join("slow-d2.sh");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "0.6.9-test"
  exit 0
fi
active_dir="{active_dir}"
lock_dir="{lock_dir}"
peak_file="{peak_file}"
slot="$active_dir/$$"
while ! mkdir "$lock_dir" 2>/dev/null; do sleep 0.005; done
touch "$slot"
count=$(ls -1 "$active_dir" | wc -l)
echo "$count" >> "$peak_file"
rmdir "$lock_dir"
sleep 0.25
printf '<svg>ok</svg>' > "$2"
while ! mkdir "$lock_dir" 2>/dev/null; do sleep 0.005; done
rm -f "$slot"
rmdir "$lock_dir"
"#,
        active_dir = active_dir.display(),
        lock_dir = lock_dir.display(),
        peak_file = peak_file.display()
    );
    fs::write(&fake_d2, script)?;
    let mut perms = fs::metadata(&fake_d2)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_d2, perms)?;

    let cfg = D2Config {
        d2_binary: fake_d2.display().to_string(),
        workdir: workdir.clone(),
        max_source_bytes: 1024 * 1024,
        max_render_bytes: 16 * 1024 * 1024,
    };

    let server = D2McpServer::with_config_and_concurrency(cfg, 2);
    assert_eq!(server.max_concurrency(), 2);
    let server_check = server.clone();

    let (server_transport, client_transport) = tokio::io::duplex(256 * 1024);
    let server_handle = tokio::spawn(async move {
        server.serve(server_transport).await?.waiting().await?;
        anyhow::Ok(())
    });

    let client = std::sync::Arc::new(SmokeClient.serve(client_transport).await?);

    // Concurrent Tokio timer proves worker threads are never blocked by sync d2 subprocesses
    // and max_concurrency() keeps reporting the configured limit (2) while permits are held.
    let heartbeat = tokio::spawn(async move {
        let mut ticks = 0usize;
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            assert_eq!(
                server_check.max_concurrency(),
                2,
                "max_concurrency() must return configured limit even under load"
            );
            ticks += 1;
        }
        ticks
    });

    // Fire 5 concurrent d2_render calls; semaphore cap=2 must limit active subprocesses to <=2
    let mut handles = Vec::new();
    for i in 0..5 {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            c.call_tool(
                CallToolRequestParams::new("d2_render").with_arguments(arguments(json!({
                    "source": format!("a{i} -> b{i}"),
                    "format": "svg",
                    "output_path": format!("out_{i}.svg"),
                    "overwrite": true
                }))),
            )
            .await
        }));
    }

    for handle in handles {
        let res = handle.await??;
        assert_eq!(res.is_error, Some(false));
    }
    assert_eq!(heartbeat.await?, 10);

    let raw_counts = fs::read_to_string(&peak_file)?;
    let observed: Vec<usize> = raw_counts
        .lines()
        .filter_map(|line| line.trim().parse::<usize>().ok())
        .collect();
    assert_eq!(observed.len(), 5, "all 5 renders must have run");
    let peak = observed.iter().copied().max().unwrap_or(0);
    assert!(
        peak <= 2,
        "concurrency cap=2 was exceeded! observed in-flight counts: {observed:?}"
    );
    assert!(
        peak >= 2,
        "expected parallel execution up to cap=2, observed: {observed:?}"
    );

    if let Ok(client) = std::sync::Arc::try_unwrap(client) {
        client.cancel().await?;
    }
    server_handle.await??;
    Ok(())
}
