//! 网络与服务可用性拨测：支持本机直测与借用已纳管 SSH 节点的全球多点并发探测。
//!
//! - **TCP**：真实 TCP 三次握手耗时（毫秒）。
//! - **HTTPS**：经 `reqwest` 发起真实 HTTP(S) 请求测 RTT 与状态码，同时单独做一次
//!   轻量 TLS 握手，用 `x509-cert` 解出叶证书 `not_after` 算出剩余天数。
//! - **DNS**：测系统解析器解析耗时与返回 IP 数量。
//! - **ICMP**：调用系统 `ping` 测单包往返（跨平台参数分离，无需提权原始套接字）。
//! - **远端 SSH 多点探测**：在已连上的纳管 SSH 节点上执行一段 POSIX sh 探测目标，
//!   全程严防命令注入（所有外部目标均单引号转义并剔除控制字符）。

use std::io::{Read as _, Write as _};
use std::net::{TcpStream as StdTcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::SharedString;
use russh::client::Handle;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use tokio::net::{TcpStream, lookup_host};
use url::Url;
use winssh_domain::probe::NetProbeKind;
use winssh_ssh::{SshHandler, exec_script};
use x509_cert::Certificate;
use x509_cert::der::Decode as _;

/// 单次拨测默认超时。
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);

/// 单个观测点的一次拨测结果。
#[derive(Clone, Debug)]
pub struct VantageProbeResult {
    pub vantage_id: SharedString,
    pub country_code: SharedString,
    pub label: SharedString,
    pub ok: bool,
    pub rtt_ms: Option<u32>,
    pub detail: SharedString,
    /// 仅 HTTPS 拨测有效：TLS 证书距离过期的剩余天数（可为负，表示已过期）。
    pub cert_days_left: Option<i64>,
}

/// 标准化 TCP 目标为 `(host, port)`。未带端口时按协议补默认端口。
pub fn parse_host_port(raw: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 允许用户粘整条 URL（如 https://example.com:8443/health）进来做 TCP/DNS/ICMP。
    if trimmed.contains("://")
        && let Ok(parsed) = Url::parse(trimmed)
        && let Some(host) = parsed.host_str()
    {
        let port = parsed.port_or_known_default().unwrap_or(default_port);
        return Some((host.to_owned(), port));
    }
    // IPv6 `[::1]:443`
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((host, after)) = rest.split_once(']')
    {
        let port = after
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        return (!host.is_empty()).then(|| (host.to_owned(), port));
    }
    // `host:port`（排除裸 IPv6 多个冒号）
    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        let host = host.split('/').next().unwrap_or(host).trim();
        return (!host.is_empty()).then(|| (host.to_owned(), port));
    }
    let host = trimmed.split('/').next().unwrap_or(trimmed).trim();
    (!host.is_empty()).then(|| (host.to_owned(), default_port))
}

/// 标准化 HTTPS 目标 URL。没写 scheme 时自动补 `https://`。
pub fn normalize_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    Url::parse(&with_scheme).ok().map(|u| u.to_string())
}

/// 从本机直接执行一次拨测。
pub async fn probe_local(
    kind: NetProbeKind,
    target: &str,
    local_cc: &str,
    local_label: &str,
) -> VantageProbeResult {
    let base = |ok: bool, rtt_ms: Option<u32>, detail: String, cert_days_left: Option<i64>| {
        VantageProbeResult {
            vantage_id: "local".into(),
            country_code: local_cc.to_owned().into(),
            label: local_label.to_owned().into(),
            ok,
            rtt_ms,
            detail: detail.into(),
            cert_days_left,
        }
    };

    match kind {
        NetProbeKind::Tcp => {
            let Some((host, port)) = parse_host_port(target, 443) else {
                return base(false, None, "目标地址无效".into(), None);
            };
            let started = Instant::now();
            match tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect((host.as_str(), port)))
                .await
            {
                Ok(Ok(_stream)) => {
                    let ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                    base(true, Some(ms.max(1)), format!("{host}:{port}"), None)
                }
                Ok(Err(err)) => base(false, None, err.to_string(), None),
                Err(_) => base(false, None, "连接超时".into(), None),
            }
        }
        NetProbeKind::Https => {
            let Some(url_str) = normalize_https_url(target) else {
                return base(false, None, "URL 格式无效".into(), None);
            };
            let client = match reqwest::Client::builder()
                .timeout(PROBE_TIMEOUT)
                .no_proxy()
                .build()
            {
                Ok(c) => c,
                Err(err) => return base(false, None, err.to_string(), None),
            };
            let started = Instant::now();
            let http_res = client.get(&url_str).send().await;
            let elapsed_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;

            // 同步抓一次叶证书有效期（仅 https 链接）。
            let cert_days = if let Ok(parsed) = Url::parse(&url_str)
                && parsed.scheme() == "https"
                && let Some(host) = parsed.host_str()
            {
                let host = host.to_owned();
                let port = parsed.port_or_known_default().unwrap_or(443);
                tokio::task::spawn_blocking(move || inspect_tls_days_left(&host, port))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            match http_res {
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    let ok = code < 500;
                    base(
                        ok,
                        Some(elapsed_ms.max(1)),
                        format!("HTTP {code}"),
                        cert_days,
                    )
                }
                Err(err) => base(false, None, err.to_string(), cert_days),
            }
        }
        NetProbeKind::Dns => {
            let Some((host, port)) = parse_host_port(target, 80) else {
                return base(false, None, "域名无效".into(), None);
            };
            let started = Instant::now();
            match tokio::time::timeout(PROBE_TIMEOUT, lookup_host((host.as_str(), port))).await {
                Ok(Ok(addrs)) => {
                    let count = addrs.count();
                    let ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                    base(count > 0, Some(ms.max(1)), format!("{count} IP"), None)
                }
                Ok(Err(err)) => base(false, None, err.to_string(), None),
                Err(_) => base(false, None, "解析超时".into(), None),
            }
        }
        NetProbeKind::Icmp => {
            let Some((host, _)) = parse_host_port(target, 80) else {
                return base(false, None, "目标无效".into(), None);
            };
            let Some(safe_host) = sanitize_host_token(&host) else {
                return base(false, None, "非法主机名".into(), None);
            };
            let started = Instant::now();
            let mut cmd = tokio::process::Command::new("ping");
            #[cfg(target_os = "windows")]
            cmd.args(["-n", "1", "-w", "3000", &safe_host]);
            #[cfg(target_os = "macos")]
            cmd.args(["-c", "1", "-W", "3000", &safe_host]);
            #[cfg(all(unix, not(target_os = "macos")))]
            cmd.args(["-c", "1", "-W", "3", &safe_host]);

            match tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let rtt = parse_ping_rtt_ms(&stdout).unwrap_or_else(|| {
                        started.elapsed().as_millis().min(u32::MAX as u128) as u32
                    });
                    base(true, Some(rtt.max(1)), "ICMP OK".into(), None)
                }
                Ok(Ok(_)) => base(false, None, "ICMP 无应答".into(), None),
                Ok(Err(err)) => base(false, None, err.to_string(), None),
                Err(_) => base(false, None, "ICMP 超时".into(), None),
            }
        }
    }
}

/// 借用一条已认证的远端 SSH 连接，从那台服务器所在的地域向目标发起拨测。
pub async fn probe_via_ssh(
    handle: &Handle<SshHandler>,
    vantage_id: &str,
    cc: &str,
    label: &str,
    kind: NetProbeKind,
    target: &str,
) -> VantageProbeResult {
    let fail = |msg: String| VantageProbeResult {
        vantage_id: vantage_id.to_owned().into(),
        country_code: cc.to_owned().into(),
        label: label.to_owned().into(),
        ok: false,
        rtt_ms: None,
        detail: msg.into(),
        cert_days_left: None,
    };

    let Some(script) = build_remote_probe_script(kind, target) else {
        return fail("目标地址无效".into());
    };

    let started = Instant::now();
    let output = match exec_script(handle, &script, Duration::from_secs(8)).await {
        Ok(out) => out,
        Err(err) => return fail(err.to_string()),
    };

    match parse_remote_probe_output(&output.stdout, started.elapsed()) {
        Some((ok, rtt_ms, detail)) => VantageProbeResult {
            vantage_id: vantage_id.to_owned().into(),
            country_code: cc.to_owned().into(),
            label: label.to_owned().into(),
            ok,
            rtt_ms,
            detail: detail.into(),
            cert_days_left: None,
        },
        None => fail(if output.stderr.trim().is_empty() {
            "远端探测失败".into()
        } else {
            output.failure_reason()
        }),
    }
}

/// 拼出在远端 Linux 节点跑的零依赖探测脚本。
/// 所有用户输入均经严格白名单校验或单引号转义，绝不发生 shell 注入。
pub fn build_remote_probe_script(kind: NetProbeKind, target: &str) -> Option<String> {
    match kind {
        NetProbeKind::Tcp => {
            let (host, port) = parse_host_port(target, 443)?;
            let safe_host = sanitize_host_token(&host)?;
            Some(format!(
                "LC_ALL=C\n\
                 t1=$(date +%s%3N 2>/dev/null || echo 0)\n\
                 if command -v nc >/dev/null 2>&1; then\n\
                   nc -z -w 3 '{safe_host}' {port} >/dev/null 2>&1 && ok=1 || ok=0\n\
                 elif command -v timeout >/dev/null 2>&1; then\n\
                   timeout 3 sh -c 'exec 3<>/dev/tcp/{safe_host}/{port}' >/dev/null 2>&1 && ok=1 || ok=0\n\
                 elif command -v curl >/dev/null 2>&1; then\n\
                   curl -sS --connect-timeout 3 'telnet://{safe_host}:{port}' >/dev/null 2>&1; rc=$?; [ \"$rc\" -eq 0 ] || [ \"$rc\" -eq 56 ] && ok=1 || ok=0\n\
                 else\n\
                   ok=0\n\
                 fi\n\
                 t2=$(date +%s%3N 2>/dev/null || echo 0)\n\
                 echo \"##PROBE $ok $((t2 - t1)) TCP\"\n"
            ))
        }
        NetProbeKind::Https => {
            let url = normalize_https_url(target)?;
            let escaped = shell_single_quote(&url);
            Some(format!(
                "LC_ALL=C\n\
                 if command -v curl >/dev/null 2>&1; then\n\
                   out=$(curl -sS -o /dev/null --max-time 5 -w '%{{http_code}} %{{time_total}}' {escaped} 2>/dev/null)\n\
                   rc=$?\n\
                   if [ \"$rc\" -eq 0 ]; then\n\
                     code=$(printf '%s' \"$out\" | awk '{{print $1}}')\n\
                     ms=$(printf '%s' \"$out\" | awk '{{printf \"%d\", $2 * 1000}}')\n\
                     [ \"$code\" -gt 0 ] && [ \"$code\" -lt 500 ] && ok=1 || ok=0\n\
                     echo \"##PROBE $ok $ms HTTP_$code\"\n\
                   else\n\
                     echo \"##PROBE 0 0 CURL_ERR_$rc\"\n\
                   fi\n\
                 else\n\
                   echo \"##PROBE 0 0 NO_CURL\"\n\
                 fi\n"
            ))
        }
        NetProbeKind::Icmp => {
            let (host, _) = parse_host_port(target, 80)?;
            let safe_host = sanitize_host_token(&host)?;
            Some(format!(
                "LC_ALL=C\n\
                 out=$(ping -c 1 -W 3 '{safe_host}' 2>/dev/null)\n\
                 if [ $? -eq 0 ]; then\n\
                   ms=$(printf '%s\\n' \"$out\" | awk -F'time=' 'NF>1{{split($2,a,\" \"); printf \"%d\", a[1]+0.5; exit}}')\n\
                   echo \"##PROBE 1 ${{ms:-1}} ICMP\"\n\
                 else\n\
                   echo \"##PROBE 0 0 TIMEOUT\"\n\
                 fi\n"
            ))
        }
        NetProbeKind::Dns => {
            let (host, _) = parse_host_port(target, 80)?;
            let safe_host = sanitize_host_token(&host)?;
            Some(format!(
                "LC_ALL=C\n\
                 t1=$(date +%s%3N 2>/dev/null || echo 0)\n\
                 out=$(getent ahosts '{safe_host}' 2>/dev/null || nslookup '{safe_host}' 2>/dev/null)\n\
                 rc=$?\n\
                 t2=$(date +%s%3N 2>/dev/null || echo 0)\n\
                 if [ \"$rc\" -eq 0 ] && [ -n \"$out\" ]; then\n\
                   echo \"##PROBE 1 $((t2 - t1)) DNS\"\n\
                 else\n\
                   echo \"##PROBE 0 0 DNS_FAIL\"\n\
                 fi\n"
            ))
        }
    }
}

/// 解析远端探测脚本输出的 `##PROBE <ok> <ms> <detail>` 行。
pub fn parse_remote_probe_output(
    stdout: &str,
    fallback_elapsed: Duration,
) -> Option<(bool, Option<u32>, String)> {
    for line in stdout.lines() {
        let Some(rest) = line.trim().strip_prefix("##PROBE ") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let ok = parts.next()? == "1";
        let ms_raw = parts.next()?.parse::<i64>().unwrap_or(0);
        let detail = parts.next().unwrap_or("").replace('_', " ");
        let rtt = if ok {
            let ms = if ms_raw > 0 && ms_raw < 60_000 {
                ms_raw as u32
            } else {
                fallback_elapsed.as_millis().min(u32::MAX as u128) as u32
            };
            Some(ms.max(1))
        } else {
            None
        };
        return Some((ok, rtt, detail));
    }
    None
}

/// 解析各平台 `ping` 输出里的 `time=12.3 ms` 或 `time<1ms`。
pub fn parse_ping_rtt_ms(stdout: &str) -> Option<u32> {
    for line in stdout.lines() {
        let lower = line.to_lowercase();
        if let Some(pos) = lower.find("time=") {
            let after = &lower[pos + 5..];
            let num: String = after
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if let Ok(val) = num.parse::<f32>() {
                return Some(val.round().max(1.) as u32);
            }
        } else if lower.contains("time<1ms") {
            return Some(1);
        }
    }
    None
}

/// 只允许合法的主机名 / IP 字符，彻底杜绝 shell 注入。
fn sanitize_host_token(host: &str) -> Option<String> {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn shell_single_quote(input: &str) -> String {
    let cleaned: String = input.chars().filter(|c| !c.is_control()).collect();
    format!("'{}'", cleaned.replace('\'', "'\\''"))
}

/// 建立一条轻量同步 TLS 连接并提取对端叶证书剩余有效期（天）。
/// 只用于读取证书有效期，不传输任何业务数据或凭据。
fn inspect_tls_days_left(host: &str, port: u16) -> Option<i64> {
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let mut tcp = StdTcpStream::connect_timeout(&addr, Duration::from_secs(4)).ok()?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(4)));

    let captured = Arc::new(Mutex::new(None::<Vec<u8>>));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = Arc::new(LeafCaptureVerifier {
        provider: provider.clone(),
        captured: captured.clone(),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();

    let server_name = ServerName::try_from(host.to_owned()).ok()?;
    let mut conn = ClientConnection::new(Arc::new(config), server_name).ok()?;
    let mut stream = rustls::Stream::new(&mut conn, &mut tcp);
    // 触发一次握手（忽略对端响应内容）。
    let _ = stream.flush();
    let mut buf = [0u8; 1];
    let _ = stream.read(&mut buf);

    let der = captured.lock().ok()?.clone()?;
    cert_days_left_from_der(&der, SystemTime::now())
}

/// 纯函数：从 X.509 DER 证书字节计算距离 `not_after` 的剩余天数。
pub fn cert_days_left_from_der(der: &[u8], now: SystemTime) -> Option<i64> {
    let cert = Certificate::from_der(der).ok()?;
    let not_after_secs = i64::try_from(
        cert.tbs_certificate
            .validity
            .not_after
            .to_unix_duration()
            .as_secs(),
    )
    .ok()?;
    let now_secs = i64::try_from(now.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    Some((not_after_secs - now_secs) / 86_400)
}

#[derive(Debug)]
struct LeafCaptureVerifier {
    provider: Arc<CryptoProvider>,
    captured: Arc<Mutex<Option<Vec<u8>>>>,
}

impl ServerCertVerifier for LeafCaptureVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut slot) = self.captured.lock() {
            *slot = Some(end_entity.as_ref().to_vec());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
#[path = "tests/net_probe.rs"]
mod tests;
