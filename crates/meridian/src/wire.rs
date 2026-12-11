use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

pub const TOKEN: &str = "MERIDIAN_NEXT_TOKEN";
pub const HOME: &str = "MERIDIAN_NEXT_HOME";
pub const PYTHON_BOUNDARY: &str = "_MERIDIAN_CALLER_BOUNDARY";
pub const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Hello {
    pub build: String,
    pub versions: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<PythonCaller>,
}
impl Hello {
    pub fn new(token: Option<String>, python: Option<PythonCaller>) -> Self {
        Self {
            build: env!("CARGO_PKG_VERSION").into(),
            versions: vec![1],
            token,
            python,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct PythonBoundary {
    pub pid_namespace: Option<String>,
    pub primary: Option<bool>,
    pub spawn: Option<bool>,
    pub sandbox: crate::state::Sandbox,
}

#[derive(Serialize, Deserialize)]
pub struct PythonCaller {
    pub id: String,
    pub workspace: PathBuf,
    pub boundary: PythonBoundary,
    pub depth: u32,
    pub max_depth: Option<u32>,
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub input: Value,
    pub op: String,
}
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum Reply {
    Ok { id: u64, ok: Value },
    Error { id: u64, error: Error },
}
#[derive(Serialize, Deserialize)]
pub struct Error {
    pub code: String,
    pub message: String,
}

#[derive(Serialize, Deserialize)]
pub struct Create {
    pub key: Uuid,
    pub cwd: PathBuf,
    pub agent: String,
    pub prompt: String,
    pub model: Option<String>,
    pub desc: Option<String>,
    pub env: BTreeMap<String, String>,
}
#[derive(Serialize, Deserialize)]
pub struct Wait {
    pub key: Uuid,
    pub handles: Vec<String>,
    pub timeout_ms: u64,
}
#[derive(Serialize, Deserialize)]
pub struct Target {
    pub handle: String,
}
#[derive(Serialize, Deserialize)]
pub struct Cancel {
    pub key: Uuid,
    pub handle: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerDecision {
    Deny,
}
#[derive(Deserialize)]
pub struct Answer {
    pub key: Uuid,
    pub handle: String,
    pub ask: String,
    pub decision: AnswerDecision,
}

pub async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    max: usize,
) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            if !line.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "partial protocol line",
                )
                .into());
            }
            return Ok(None);
        }
        let end = buf.iter().position(|b| *b == b'\n').map(|i| i + 1);
        let n = end.unwrap_or(buf.len());
        ensure!(line.len() + n <= max, "protocol line too large");
        line.extend_from_slice(&buf[..n]);
        reader.consume(n);
        if end.is_some() {
            return Ok(Some(line));
        }
    }
}
pub async fn read<T: serde::de::DeserializeOwned>(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> Result<Option<T>> {
    read_line(reader, LIMIT)
        .await?
        .map(|line| serde_json::from_slice(&line).map_err(Into::into))
        .transpose()
}
pub async fn write(writer: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    writer.write_all(&encode(value)?).await?;
    Ok(())
}

pub fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= LIMIT, "protocol line too large");
    Ok(bytes)
}
