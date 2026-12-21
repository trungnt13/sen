use anyhow::Context;
use codex_client::HttpClient;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use std::io::BufRead;
use std::io::Read;
use std::io::Write;
use std::time::Duration;

// Match the bridge's 1 MiB request cap, with room for the pipe framing.
const MAX_REQUEST_FRAME_BYTES: u64 = 1024 * 1024 + 128;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BridgeOperation {
    List,
    Attest,
    Call,
}

struct NativeToolClient {
    client: HttpClient,
    url: String,
    token: String,
    timeout: Duration,
    unbounded_calls: bool,
}

/// Serves newline-delimited native tool requests without loading CLI configuration.
pub fn run_native_tool_cli() -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::args_os().nth(/*n*/ 2).is_none(),
        "ASM native tools take requests on stdin, not command-line arguments"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let bridge = {
        let _entered = runtime.enter();
        NativeToolClient::from_descriptor()?
    };
    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    let mut frame = Vec::new();
    loop {
        frame.clear();
        let bytes = stdin
            .by_ref()
            .take(/*limit*/ MAX_REQUEST_FRAME_BYTES + 1)
            .read_until(b'\n', &mut frame)?;
        if bytes == 0 {
            return Ok(());
        }
        anyhow::ensure!(
            bytes as u64 <= MAX_REQUEST_FRAME_BYTES && frame.ends_with(b"\n"),
            "Invalid ASM native tool request frame"
        );
        let (id, operation, body): (u64, BridgeOperation, Value) = serde_json::from_slice(&frame)?;
        let result = runtime
            .block_on(bridge.request(operation, &body))
            .unwrap_or_else(|error| json!({"isError":true,"error":error.to_string()}));
        serde_json::to_writer(&mut stdout, &(id, result))?;
        writeln!(stdout)?;
        stdout.flush()?;
    }
}

impl NativeToolClient {
    fn from_descriptor() -> anyhow::Result<Self> {
        let descriptor_path = std::env::var_os("ASM_NATIVE_DESCRIPTOR")
            .context("ASM native tools are available only inside managed native children")?;
        let descriptor: Value = serde_json::from_slice(&std::fs::read(descriptor_path)?)?;
        let url = descriptor["url"]
            .as_str()
            .context("Missing ASM bridge URL")?;
        let token = descriptor["token"]
            .as_str()
            .context("Missing ASM bridge credential")?;
        let timeout = descriptor["timeoutMs"]
            .as_u64()
            .context("Missing ASM bridge timeout")?;
        // Child credentials must stay on the local connection, not an inherited proxy.
        let client = codex_client::HttpClientBuilder::new()
            .without_redirects()
            .without_request_logging()
            .connect_timeout(Duration::from_secs(/*secs*/ 10))
            .build_direct()?;
        Ok(Self {
            client,
            url: url.to_owned(),
            token: token.to_owned(),
            timeout: Duration::from_millis(timeout),
            unbounded_calls: descriptor["unboundedCalls"] == true,
        })
    }

    #[tracing::instrument(skip_all, err)]
    async fn request(&self, operation: BridgeOperation, body: &Value) -> anyhow::Result<Value> {
        let route = match operation {
            BridgeOperation::List => "/tools",
            BridgeOperation::Attest => "/attest",
            BridgeOperation::Call => "/call",
        };
        let request = self
            .client
            .post(format!("{}{route}", self.url))
            .bearer_auth(&self.token);
        // Canonical tools own their deadlines and ASM cancels them with their turn.
        let request = if matches!(operation, BridgeOperation::Call) && self.unbounded_calls {
            request
        } else {
            request.timeout(self.timeout)
        };
        Ok(request
            .json(body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}
