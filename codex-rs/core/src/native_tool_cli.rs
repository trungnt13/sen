use anyhow::Context;
use anyhow::bail;
use serde_json::Value;
use serde_json::json;
use std::io::Read;
use std::io::Write;

/// Runs the child-only communication helper without loading CLI configuration.
pub fn run_native_tool_cli() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(call_native_tool());
    let response = match &result {
        Ok(response) => response.clone(),
        Err(error) => json!({"isError":true,"error":error.to_string()}),
    };
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &response)?;
    writeln!(stdout)?;
    result?;
    if response["isError"] == true {
        bail!("ASM tool returned an error");
    }
    Ok(())
}

#[tracing::instrument(skip_all, err)]
async fn call_native_tool() -> anyhow::Result<Value> {
    let arguments = std::env::args().skip(/*n*/ 2).collect::<Vec<_>>();
    let descriptor = std::env::var_os("ASM_NATIVE_DESCRIPTOR")
        .context("ASM native tools are available only inside managed native children")?;
    let descriptor: Value = serde_json::from_slice(&std::fs::read(descriptor)?)?;
    let url = descriptor["url"]
        .as_str()
        .context("Missing ASM bridge URL")?;
    let token = descriptor["token"]
        .as_str()
        .context("Missing ASM bridge credential")?;
    let (route, body) = match arguments.as_slice() {
        [command] if command == "list" => ("/tools", json!({})),
        [command, ..] if command == "call" || command == "attest" => {
            let mut input = String::new();
            std::io::stdin()
                .take(/*limit*/ 1024 * 1024 + 1)
                .read_to_string(&mut input)?;
            if input.len() > 1024 * 1024 {
                bail!("ASM tool arguments exceed 1 MiB");
            }
            let body: Value = serde_json::from_str(&input)?;
            if command == "attest" {
                ("/attest", body)
            } else {
                let name = arguments
                    .get(/*index*/ 1)
                    .context("Missing ASM tool name")?;
                ("/call", json!({"name":name,"arguments":body}))
            }
        }
        _ => bail!("Usage: --asm-native-tools list | call <name> (JSON arguments on stdin)"),
    };
    // Child credentials must stay on the local connection, not an inherited proxy.
    let client = codex_client::HttpClientBuilder::new()
        .without_redirects()
        .without_request_logging()
        .connect_timeout(std::time::Duration::from_secs(/*secs*/ 10))
        .build_direct()?;
    let request = client.post(format!("{url}{route}")).bearer_auth(token);
    // Canonical tools own their deadlines and ASM cancels them with their turn.
    // Startup metadata retains its bounded transport timeout.
    let request = if route == "/call" && descriptor["unboundedCalls"] == true {
        request
    } else {
        request.timeout(std::time::Duration::from_millis(
            descriptor["timeoutMs"]
                .as_u64()
                .context("Missing ASM bridge timeout")?,
        ))
    };
    let response: Value = request
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(response)
}
