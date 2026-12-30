use n_protocol::auth::*;
use n_protocol::config::*;
use n_protocol::dto::*;
use n_protocol::error::*;
use n_protocol::review::*;
use reqwest::header::AUTHORIZATION;
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use super::credential_store::CredentialStore;

fn require_current_server(response: &reqwest::Response) -> Result<(), ApiErrorResponse> {
    n_protocol::version::require_current_peer(
        "服务端",
        response
            .headers()
            .get(n_protocol::version::RELEASE_HEADER)
            .and_then(|v| v.to_str().ok()),
        response
            .headers()
            .get(n_protocol::version::API_HEADER)
            .and_then(|v| v.to_str().ok()),
    )
}

#[cfg(test)]
mod version_tests {
    use super::*;
    use std::io::{Read, Write};

    #[tokio::test]
    async fn both_http_clients_block_insecure_saved_urls_and_redirects() {
        let old = RemoteApiClient::new(Arc::new(CredentialStore::fixture("http://192.0.2.1:8081")));
        assert!(old.request(Method::POST, "login").build().is_err());
        assert!(old.download_request(Method::GET, "backup").build().is_err());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let api = RemoteApiClient::new(Arc::new(CredentialStore::fixture(&origin)));
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                stream.read(&mut request).unwrap();
                stream.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/other\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
            }
        });
        for request in [
            api.request(Method::POST, "login"),
            api.download_request(Method::GET, "backup"),
        ] {
            assert_eq!(
                request.send().await.unwrap().status(),
                StatusCode::TEMPORARY_REDIRECT
            );
        }
        server.join().unwrap();
    }

    async fn mock_response(headers: &str) -> reqwest::Response {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let raw =
            format!("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n{headers}\r\n[]");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = [0; 4096];
            stream.read(&mut request).unwrap();
            stream.write_all(raw.as_bytes()).unwrap();
        });
        let response = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
            .get(format!("http://{address}/api/v2/review/outcomes"))
            .send()
            .await
            .unwrap();
        server.join().unwrap();
        response
    }

    #[tokio::test]
    async fn successful_old_or_unversioned_responses_are_rejected_before_decoding() {
        for headers in [
            String::new(),
            format!(
                "{}: 3.0.1\r\n{}: v1\r\n",
                n_protocol::version::RELEASE_HEADER,
                n_protocol::version::API_HEADER
            ),
        ] {
            let response = mock_response(&headers).await;
            assert_eq!(
                require_current_server(&response).unwrap_err().code,
                "UPGRADE_REQUIRED"
            );
        }
        let response = mock_response(&format!(
            "{}: {}\r\n{}: {}\r\n",
            n_protocol::version::RELEASE_HEADER,
            n_protocol::CURRENT_SERVER_VERSION,
            n_protocol::version::API_HEADER,
            n_protocol::API_VERSION
        ))
        .await;
        assert!(require_current_server(&response).is_ok());
    }
}

pub struct RemoteApiClient {
    client: Client,
    download_client: Client,
    credentials: Arc<CredentialStore>,
}

impl RemoteApiClient {
    pub fn new(credentials: Arc<CredentialStore>) -> Self {
        let client = Client::builder()
            // WebSocket uses a direct socket too. Do not route REST through an
            // unrelated system proxy (which can leave HTTP offline while WS works).
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(10))
            .tcp_keepalive(Duration::from_secs(10))
            .pool_max_idle_per_host(10)
            .build()
            .expect("初始化受保护的 HTTP 客户端失败");

        let download_client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(300))
            .timeout(Duration::from_secs(600))
            .pool_idle_timeout(Duration::from_secs(30))
            .tcp_keepalive(Duration::from_secs(30))
            .build()
            .expect("初始化受保护的 HTTP 客户端失败");

        Self {
            client,
            download_client,
            credentials,
        }
    }

    pub fn server_url(&self) -> String {
        self.credentials.get_server_url()
    }

    fn build_request(&self, client: &Client, method: Method, path: &str) -> RequestBuilder {
        let Ok(base) = super::endpoint::validate(&self.server_url()) else {
            // An invalid URL yields a builder error before headers or data can be sent,
            // including when an older client_auth.json was loaded from disk.
            return client.request(method, "");
        };
        let full_url = format!(
            "{base}/api/{}/{}",
            n_protocol::API_VERSION,
            path.trim_start_matches('/')
        );
        let mut builder = client
            .request(method, &full_url)
            .header(
                n_protocol::version::RELEASE_HEADER,
                n_protocol::CURRENT_SERVER_VERSION,
            )
            .header(n_protocol::version::API_HEADER, n_protocol::API_VERSION);

        let token = self.credentials.get_token();
        if !token.is_empty() {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }

        let device_id = self.credentials.get_device_id();
        if !device_id.is_empty() {
            builder = builder.header("X-Device-Id", device_id);
        }

        builder
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.build_request(&self.client, method, path)
    }

    fn download_request(&self, method: Method, path: &str) -> RequestBuilder {
        self.build_request(&self.download_client, method, path)
    }

    async fn execute<T: DeserializeOwned>(
        &self,
        rb: RequestBuilder,
    ) -> Result<T, ApiErrorResponse> {
        self.execute_with_retry(rb, true, None).await
    }

    async fn execute_with_retry<T: DeserializeOwned>(
        &self,
        rb: RequestBuilder,
        can_retry: bool,
        trace_id: Option<&str>,
    ) -> Result<T, ApiErrorResponse> {
        let attempt_started = std::time::Instant::now();
        let attempt = if can_retry { 1 } else { 2 };
        if let Some(trace_id) = trace_id {
            tracing::info!(trace_id, attempt, "K线HTTP请求发送");
        }
        let retry_clone = if can_retry { rb.try_clone() } else { None };
        let resp = match rb.send().await {
            Ok(r) => r,
            Err(e) => {
                if let Some(trace_id) = trace_id {
                    tracing::warn!(trace_id, attempt, elapsed_ms = attempt_started.elapsed().as_millis(), error = %e, "K线HTTP连接/响应头失败");
                }
                if let Some(retry_rb) = retry_clone {
                    tracing::warn!("⚠️ [RemoteAPI] 网络请求中断，正在自动重试一次: {e}");
                    return Box::pin(self.execute_with_retry(retry_rb, false, trace_id)).await;
                }
                tracing::error!("❌ [RemoteAPI] 网络请求失败: {e}");
                return Err(ApiErrorResponse::new(
                    "NETWORK_ERROR",
                    if trace_id.is_some() && e.is_timeout() {
                        "等待K线响应头超时".to_owned()
                    } else {
                        format!("网络请求失败: {e}")
                    },
                    "",
                ));
            }
        };

        // A successful response from an old server is still an error. Never
        // decode it as the current schema or retry a version mismatch.
        require_current_server(&resp)?;
        let status = resp.status();
        let url = resp.url().clone();
        if let Some(trace_id) = trace_id {
            tracing::info!(trace_id, attempt, status = %status, headers_ms = attempt_started.elapsed().as_millis(), server_timing = ?resp.headers().get("Server-Timing"), content_encoding = ?resp.headers().get("Content-Encoding"), content_length = ?resp.content_length(), "K线HTTP响应头到达");
        }
        if status.is_success() {
            let body_started = std::time::Instant::now();
            let bytes = match resp.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    if let Some(trace_id) = trace_id {
                        tracing::warn!(trace_id, attempt, elapsed_ms = attempt_started.elapsed().as_millis(), error = %e, "K线HTTP响应体读取失败");
                    }
                    if let Some(retry_rb) = retry_clone {
                        tracing::warn!(
                            "⚠️ [RemoteAPI] 读取数据流中断，正在自动重试一次 ({}): {e}",
                            url
                        );
                        return Box::pin(self.execute_with_retry(retry_rb, false, trace_id)).await;
                    }
                    tracing::error!("❌ [RemoteAPI] 读取响应流失败 ({}): {e}", url);
                    return Err(ApiErrorResponse::new(
                        "READ_ERROR",
                        if trace_id.is_some() && e.is_timeout() {
                            "读取K线响应正文超时".to_owned()
                        } else {
                            format!("读取服务端响应流失败: {e}")
                        },
                        "",
                    ));
                }
            };
            if let Some(trace_id) = trace_id {
                tracing::info!(
                    trace_id,
                    attempt,
                    body_read_ms = body_started.elapsed().as_millis(),
                    total_ms = attempt_started.elapsed().as_millis(),
                    bytes = bytes.len(),
                    "K线HTTP响应体读取完成"
                );
            }
            let parse_started = std::time::Instant::now();
            let data = match serde_json::from_slice::<T>(&bytes) {
                Ok(d) => d,
                Err(e) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let preview = if text.len() > 300 {
                        format!(
                            "{}... (len: {})",
                            text.chars().take(300).collect::<String>(),
                            text.len()
                        )
                    } else {
                        text.to_string()
                    };
                    tracing::error!(
                        "❌ [RemoteAPI] 解析响应 JSON 失败 ({}): {e} | 内容: {preview}",
                        url
                    );
                    return Err(ApiErrorResponse::new(
                        "PARSE_ERROR",
                        format!("解析服务端响应失败: {e}"),
                        "",
                    ));
                }
            };
            if let Some(trace_id) = trace_id {
                tracing::info!(
                    trace_id,
                    attempt,
                    parse_ms = parse_started.elapsed().as_millis(),
                    total_ms = attempt_started.elapsed().as_millis(),
                    "K线HTTP JSON解析完成"
                );
            }
            Ok(data)
        } else {
            let text = resp.text().await.unwrap_or_default();
            if let Some(trace_id) = trace_id {
                tracing::warn!(trace_id, attempt, status = %status, total_ms = attempt_started.elapsed().as_millis(), "K线HTTP服务端返回错误");
            }
            tracing::error!("❌ [RemoteAPI] 请求失败 [{status}] {url} -> {text}");
            if status == StatusCode::UNAUTHORIZED {
                Err(ApiErrorResponse::new(
                    "UNAUTHORIZED",
                    "认证失败或Token已过期",
                    "",
                ))
            } else if status == StatusCode::FORBIDDEN {
                Err(ApiErrorResponse::new("FORBIDDEN", "无权访问此资源", ""))
            } else if status == StatusCode::UPGRADE_REQUIRED {
                Err(ApiErrorResponse::new(
                    "UPGRADE_REQUIRED",
                    "版本不匹配，请将客户端和服务端同时升级到同一最新版本后继续使用",
                    "",
                ))
            } else {
                match serde_json::from_str::<ApiErrorResponse>(&text) {
                    Ok(err) => Err(err),
                    Err(_) => Err(ApiErrorResponse::new(
                        "SERVER_ERROR",
                        format!("服务端返回错误状态码: {status}"),
                        "",
                    )),
                }
            }
        }
    }

    async fn execute_empty(&self, rb: RequestBuilder) -> Result<(), ApiErrorResponse> {
        let retry_clone = rb.try_clone();
        let resp = match rb.send().await {
            Ok(r) => r,
            Err(e) => {
                if let Some(retry_rb) = retry_clone {
                    tracing::warn!("⚠️ [RemoteAPI] 网络请求中断，正在自动重试一次: {e}");
                    match retry_rb.send().await {
                        Ok(r) => r,
                        Err(e2) => {
                            tracing::error!("❌ [RemoteAPI] 重试后网络请求仍失败: {e2}");
                            return Err(ApiErrorResponse::new(
                                "NETWORK_ERROR",
                                format!("网络请求失败: {e2}"),
                                "",
                            ));
                        }
                    }
                } else {
                    tracing::error!("❌ [RemoteAPI] 网络请求失败: {e}");
                    return Err(ApiErrorResponse::new(
                        "NETWORK_ERROR",
                        format!("网络请求失败: {e}"),
                        "",
                    ));
                }
            }
        };

        require_current_server(&resp)?;
        let status = resp.status();
        let url = resp.url().clone();
        if status.is_success() {
            Ok(())
        } else {
            let text = resp.text().await.unwrap_or_default();
            tracing::error!("❌ [RemoteAPI] 请求失败 [{status}] {url} -> {text}");
            if status == StatusCode::UNAUTHORIZED {
                Err(ApiErrorResponse::new(
                    "UNAUTHORIZED",
                    "认证失败或Token已过期",
                    "",
                ))
            } else if status == StatusCode::FORBIDDEN {
                Err(ApiErrorResponse::new("FORBIDDEN", "无权访问此资源", ""))
            } else {
                match serde_json::from_str::<ApiErrorResponse>(&text) {
                    Ok(err) => Err(err),
                    Err(_) => Err(ApiErrorResponse::new(
                        "SERVER_ERROR",
                        format!("服务端返回错误状态码: {status}"),
                        "",
                    )),
                }
            }
        }
    }

    // ── Meta & Status ──

    pub async fn get_meta(&self) -> Result<MetaDto, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "meta")).await
    }

    pub async fn get_server_status(&self) -> Result<ServerStatusDto, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "status")).await
    }

    // ── Devices ──

    pub async fn list_devices(&self) -> Result<Vec<DeviceItemDto>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "devices")).await
    }

    pub async fn revoke_device(&self, device_id: &str) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::DELETE, &format!("devices/{device_id}")))
            .await
    }

    pub async fn update_device_role(
        &self,
        device_id: &str,
        role: &str,
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct RoleReq<'a> {
            role: &'a str,
        }
        self.execute_empty(
            self.request(Method::PUT, &format!("devices/{device_id}/role"))
                .json(&RoleReq { role }),
        )
        .await
    }

    pub async fn pair_device(
        &self,
        req: &DeviceRegisterRequest,
    ) -> Result<DeviceRegisterResponse, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "devices/register").json(req))
            .await
    }

    // ── Symbols & Groups ──

    pub async fn get_symbols(&self) -> Result<Vec<SymbolDto>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "symbols")).await
    }

    pub async fn list_groups(&self) -> Result<Vec<GroupDto>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "groups")).await
    }

    pub async fn create_group(&self, name: &str) -> Result<GroupDto, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            name: &'a str,
        }
        self.execute(self.request(Method::POST, "groups").json(&Body { name }))
            .await
    }

    pub async fn rename_group(&self, id: i64, name: &str) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            name: &'a str,
        }
        self.execute_empty(
            self.request(Method::PUT, &format!("groups/{id}"))
                .json(&Body { name }),
        )
        .await
    }

    pub async fn delete_group(&self, id: i64) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::DELETE, &format!("groups/{id}")))
            .await
    }

    pub async fn get_group_symbols(
        &self,
        group_id: i64,
    ) -> Result<Vec<SymbolDto>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("groups/{group_id}/symbols")))
            .await
    }

    pub async fn list_symbol_groups(
        &self,
        symbol: &str,
    ) -> Result<Vec<GroupDto>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("symbols/{symbol}/groups")))
            .await
    }

    pub async fn add_symbol_to_group(
        &self,
        group_id: i64,
        symbol: &str,
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            code: &'a str,
        }
        self.execute_empty(
            self.request(Method::POST, &format!("groups/{group_id}/symbols"))
                .json(&Body { code: symbol }),
        )
        .await
    }

    pub async fn remove_symbol_from_group(
        &self,
        group_id: i64,
        symbol: &str,
    ) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(
            Method::DELETE,
            &format!("groups/{group_id}/symbols/{symbol}"),
        ))
        .await
    }

    pub async fn reorder_groups(
        &self,
        ids: &[i64],
        all_position: i64,
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            ids: &'a [i64],
            all_position: i64,
        }
        self.execute_empty(
            self.request(Method::POST, "groups/reorder")
                .json(&Body { ids, all_position }),
        )
        .await
    }

    pub async fn get_group_all_position(&self) -> Result<i64, ApiErrorResponse> {
        let r: i64 = self
            .execute(self.request(Method::GET, "groups/all-position"))
            .await?;
        Ok(r)
    }

    pub async fn reorder_group_symbols(
        &self,
        group_id: i64,
        codes: &[String],
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            codes: &'a [String],
        }
        self.execute_empty(
            self.request(Method::POST, &format!("groups/{group_id}/reorder-symbols"))
                .json(&Body { codes }),
        )
        .await
    }

    pub async fn reorder_symbols(&self, codes: &[String]) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            codes: &'a [String],
        }
        self.execute_empty(
            self.request(Method::POST, "symbols/reorder")
                .json(&Body { codes }),
        )
        .await
    }

    pub async fn add_symbol(&self, code: &str) -> Result<usize, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            code: &'a str,
        }
        let r: usize = self
            .execute(self.request(Method::POST, "symbols").json(&Body { code }))
            .await?;
        Ok(r)
    }

    pub async fn search_contracts(
        &self,
        keyword: &str,
    ) -> Result<Vec<ContractSuggestionDto>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("contracts/search?keyword={keyword}")))
            .await
    }

    pub async fn remove_symbol(&self, code: &str) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::DELETE, &format!("symbols/{code}")))
            .await
    }

    pub async fn set_symbol_flags(
        &self,
        code: &str,
        watchlist: bool,
        enabled: bool,
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            code: &'a str,
            watchlist: bool,
            enabled: bool,
        }
        self.execute_empty(self.request(Method::POST, "symbols/flags").json(&Body {
            code,
            watchlist,
            enabled,
        }))
        .await
    }

    pub async fn set_symbol_tick(&self, code: &str, tick: f64) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            code: &'a str,
            tick: f64,
        }
        self.execute_empty(
            self.request(Method::POST, "symbols/tick")
                .json(&Body { code, tick }),
        )
        .await
    }

    pub async fn set_symbol_followed(
        &self,
        code: &str,
        followed: bool,
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            code: &'a str,
            followed: bool,
        }
        self.execute_empty(
            self.request(Method::POST, "symbols/followed")
                .json(&Body { code, followed }),
        )
        .await
    }

    pub async fn enrich_symbol_names(&self) -> Result<usize, ApiErrorResponse> {
        let r: usize = self
            .execute(self.request(Method::POST, "symbols/enrich"))
            .await?;
        Ok(r)
    }

    pub async fn refresh_symbol_list(&self) -> Result<usize, ApiErrorResponse> {
        let r: usize = self
            .execute(self.request(Method::POST, "symbols/refresh"))
            .await?;
        Ok(r)
    }

    // ── Klines & Quotes ──

    pub async fn get_klines(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
        before: Option<i64>,
    ) -> Result<Vec<KlineDto>, ApiErrorResponse> {
        let mut path = format!("klines/{symbol}/{timeframe}?");
        if let Some(l) = limit {
            path.push_str(&format!("limit={l}&"));
        }
        if let Some(b) = before {
            path.push_str(&format!("before={b}&"));
        }
        self.execute(self.request(Method::GET, &path)).await
    }

    pub async fn get_chart_klines(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
        before: Option<i64>,
        trace_id: &str,
    ) -> Result<ChartKlineResponse, ApiErrorResponse> {
        let mut path = format!("chart-klines/{symbol}/{timeframe}?");
        if let Some(l) = limit {
            path.push_str(&format!("limit={l}&"));
        }
        if let Some(b) = before {
            path.push_str(&format!("before={b}&"));
        }
        // Chart responses are small when healthy. A stalled body used to consume the
        // full 30s command deadline, cancelling execute_with_retry just as it began
        // its second attempt. Bound each attempt so the built-in retry can finish.
        self.execute_with_retry(
            self.request(Method::GET, &path)
                .timeout(Duration::from_secs(8))
                .header("X-Ntrend-Trace-Id", trace_id),
            true,
            Some(trace_id),
        )
        .await
    }

    pub async fn get_intraday_chart(
        &self,
        symbol: &str,
    ) -> Result<IntradayChartResponse, ApiErrorResponse> {
        let path = format!("intraday/{symbol}");
        self.execute(self.request(Method::GET, &path)).await
    }

    pub async fn get_trend_series(
        &self,
        symbol: &str,
        timeframe: &str,
        limit: Option<usize>,
    ) -> Result<Vec<TrendPointDto>, ApiErrorResponse> {
        let mut path = format!("trend-series/{symbol}/{timeframe}?");
        if let Some(l) = limit {
            path.push_str(&format!("limit={l}"));
        }
        self.execute(self.request(Method::GET, &path)).await
    }

    pub async fn get_market_snapshot(&self) -> Result<Vec<MarketSnapshot>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "quotes")).await
    }

    // ── Manual Levels ──

    pub async fn list_manual_levels(
        &self,
        symbol: Option<&str>,
        timeframe: Option<&str>,
        active_only: bool,
    ) -> Result<Vec<ManualLevelDto>, ApiErrorResponse> {
        let mut path = format!("manual-levels?active_only={active_only}&");
        if let Some(s) = symbol {
            path.push_str(&format!("symbol={s}&"));
        }
        if let Some(tf) = timeframe {
            path.push_str(&format!("timeframe={tf}&"));
        }
        self.execute(self.request(Method::GET, &path)).await
    }

    pub async fn create_manual_level(
        &self,
        input: &ManualLevelInput,
    ) -> Result<ManualLevelDto, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "manual-levels").json(input))
            .await
    }

    pub async fn update_manual_level(
        &self,
        id: i64,
        input: &ManualLevelInput,
    ) -> Result<ManualLevelDto, ApiErrorResponse> {
        self.execute(
            self.request(Method::PUT, &format!("manual-levels/{id}"))
                .json(input),
        )
        .await
    }

    pub async fn set_manual_level_monitoring(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<ManualLevelDto, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body {
            enabled: bool,
        }
        self.execute(
            self.request(Method::POST, &format!("manual-levels/{id}/monitoring"))
                .json(&Body { enabled }),
        )
        .await
    }

    pub async fn archive_manual_level(&self, id: i64) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::POST, &format!("manual-levels/{id}/archive")))
            .await
    }

    pub async fn delete_manual_level(&self, id: i64) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::DELETE, &format!("manual-levels/{id}")))
            .await
    }

    pub async fn get_manual_level_events(
        &self,
        id: i64,
    ) -> Result<Vec<ManualLevelEventDto>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("manual-levels/{id}/events")))
            .await
    }

    pub async fn get_zone_monitor(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/zone-monitor")).await
    }

    pub async fn get_zone_snapshot(&self, symbol: &str) -> Result<Value, ApiErrorResponse> {
        if symbol.is_empty() || !symbol.bytes().any(|b| b.is_ascii_alphanumeric())
            || !symbol.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
            return Err(ApiErrorResponse::new("INVALID_SYMBOL", "品种代码无效", ""));
        }
        self.execute(self.request(Method::GET, &format!("signals/zones/{symbol}?chart=true"))).await
    }

    pub async fn get_latest_energy(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/energy-latest"))
            .await
    }

    pub async fn get_active_events(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/active"))
            .await
    }

    pub async fn get_active_single_bars(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/active-single-bars"))
            .await
    }

    // ── Actions ──

    pub async fn refresh_data_now(&self) -> Result<RefreshStats, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "actions/refresh"))
            .await
    }

    pub async fn run_scan_now(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "actions/scan"))
            .await
    }

    pub async fn run_scan_fast_now(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "actions/scan-fast"))
            .await
    }

    pub async fn rebuild_events_now(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.download_request(Method::POST, "actions/rebuild-events"))
            .await
    }

    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn refresh_outcomes_now(&self) -> Result<OutcomeRefresh, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "review/outcomes/refresh"))
            .await
    }

    // ── Signals & Outcomes ──

    pub async fn review_metadata(&self) -> Result<ReviewMetadata, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "review/metadata"))
            .await
    }
    pub async fn review_strategy(
        &self,
        request: &StrategyReviewQuery,
    ) -> Result<StrategyReviewPage, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "review/strategy").json(request))
            .await
    }
    pub async fn review_query(
        &self,
        request: &ReviewQuery,
    ) -> Result<ReviewQueryResponse, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "review/query").json(request))
            .await
    }
    pub async fn review_items(
        &self,
        snapshot_id: &str,
        request: &ReviewPageRequest,
    ) -> Result<ReviewItemsPage, ApiErrorResponse> {
        self.execute(
            self.request(Method::GET, &format!("review/queries/{snapshot_id}/items"))
                .query(request),
        )
        .await
    }
    pub async fn review_aggregate(
        &self,
        request: &ReviewAggregateRequest,
    ) -> Result<ReviewAggregateResponse, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "review/aggregate").json(request))
            .await
    }
    pub async fn review_detail(
        &self,
        event_id: i64,
        version: Option<&str>,
    ) -> Result<ReviewResultDetail, ApiErrorResponse> {
        let mut request = self.request(Method::GET, &format!("review/signals/{event_id}/detail"));
        if let Some(version) = version {
            request = request.query(&[("version", version)]);
        }
        self.execute(request).await
    }
    pub async fn review_holding(
        &self,
        event_id: i64,
        version: &str,
        request: &ReviewPageRequest,
    ) -> Result<ReviewHoldingPage, ApiErrorResponse> {
        self.execute(
            self.request(Method::GET, &format!("review/signals/{event_id}/holding"))
                .query(&[("version", version)])
                .query(request),
        )
        .await
    }
    pub async fn review_rebuild(
        &self,
        request: &ReviewRebuildRequest,
    ) -> Result<ReviewJob, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "review/rebuild").json(request))
            .await
    }
    pub async fn review_job(&self, job_id: &str) -> Result<ReviewJob, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("review/jobs/{job_id}")))
            .await
    }
    pub async fn review_signal_instances(
        &self,
        event_id: i64,
        refresh: bool,
    ) -> Result<ReviewSignalInstances, ApiErrorResponse> {
        self.execute(
            self.request(Method::GET, &format!("review/signals/{event_id}/instances"))
                .query(&[("refresh", refresh)]),
        )
        .await
    }
    pub async fn review_instances_batch(
        &self,
        request: &ReviewInstanceBatchRequest,
    ) -> Result<ReviewInstanceBatchResponse, ApiErrorResponse> {
        self.execute(
            self.request(Method::POST, "review/instances/batch")
                .json(request),
        )
        .await
    }
    pub async fn review_instances_summary(
        &self,
        request: &ReviewInstanceSummaryRequest,
    ) -> Result<ReviewInstanceSummaryResponse, ApiErrorResponse> {
        self.execute(
            self.request(Method::POST, "review/instances/summary")
                .json(request),
        )
        .await
    }
    pub async fn review_instance_overview(
        &self,
        request: &ReviewInstanceOverviewRequest,
    ) -> Result<ReviewInstanceOverviewResponse, ApiErrorResponse> {
        self.execute(
            self.request(Method::POST, "review/instances/overview")
                .json(request),
        )
        .await
    }

    // LEGACY_REVIEW_API: current review store/chart call get_review_stats,
    // get_recent_outcomes/get_review_page, get_review_signal and refresh_outcomes_now.
    // Replace with typed review_* methods above; deletion gates/tests: docs/review-api.md.
    // Preserve original response and strategy semantics until migration is validated.
    pub async fn get_review_stats(
        &self,
        dimension: &str,
        scope: &str,
        version: Option<&str>,
        score_min: Option<f64>,
        score_max: Option<f64>,
    ) -> Result<Value, ApiErrorResponse> {
        let mut path = format!("review/stats?dimension={dimension}&scope={scope}&");
        if let Some(v) = version {
            path.push_str(&format!("version={v}&"));
        }
        if let Some(s) = score_min {
            path.push_str(&format!("score_min={s}&"));
        }
        if let Some(s) = score_max {
            path.push_str(&format!("score_max={s}&"));
        }
        self.execute(self.request(Method::GET, &path)).await
    }

    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn get_recent_outcomes(
        &self,
        limit: Option<usize>,
        filters: Option<&RecentOutcomeFilters>,
    ) -> Result<Value, ApiErrorResponse> {
        let mut request = self.request(Method::GET, "review/outcomes");
        if let Some(limit) = limit {
            request = request.query(&[("limit", limit)]);
        }
        if let Some(filters) = filters {
            request = request.query(filters);
        }
        self.execute(request).await
    }

    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn get_review_page(
        &self,
        limit: usize,
        offset: usize,
        filters: &RecentOutcomeFilters,
    ) -> Result<Value, ApiErrorResponse> {
        self.execute(
            self.request(Method::GET, "review/outcomes")
                .query(filters)
                .query(&[("limit", limit), ("offset", offset)])
                .query(&[("paged", true)]),
        )
        .await
    }

    // LEGACY_REVIEW_API: current UI store/workbench/chart; preserve original response and strategy semantics.
    // Replacement/removal gates: docs/review-api.md; regression: tests/reviewBrowser.test.cjs.
    pub async fn get_review_signal(&self, event_id: i64) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("review/signal/{event_id}")))
            .await
    }

    pub async fn get_signal_user_data(
        &self,
        event_id: i64,
    ) -> Result<SignalUserData, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("annotations/{event_id}")))
            .await
    }

    pub async fn add_signal_annotation(
        &self,
        event_id: i64,
        content: &str,
    ) -> Result<SignalAnnotationDto, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            event_id: i64,
            content: &'a str,
        }
        self.execute(
            self.request(Method::POST, "annotations")
                .json(&Body { event_id, content }),
        )
        .await
    }

    pub async fn delete_signal_annotation(&self, id: i64) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::DELETE, &format!("annotations/{id}")))
            .await
    }

    pub async fn set_signal_decision(
        &self,
        event_id: i64,
        opened: bool,
    ) -> Result<SignalDecisionDto, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body {
            event_id: i64,
            opened: bool,
        }
        self.execute(
            self.request(Method::POST, "decisions")
                .json(&Body { event_id, opened }),
        )
        .await
    }

    pub async fn get_v2_models(&self) -> Result<Vec<V2ModelRow>, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "v2/models")).await
    }

    pub async fn get_v2_dataset_report(&self) -> Result<V2ReportBundle, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "v2/report")).await
    }

    pub async fn get_v2_predictions(
        &self,
        model_id: Option<&str>,
    ) -> Result<Vec<V2PredictionRow>, ApiErrorResponse> {
        let mut path = "v2/predictions?".to_string();
        if let Some(m) = model_id {
            path.push_str(&format!("model_id={m}"));
        }
        self.execute(self.request(Method::GET, &path)).await
    }

    pub async fn set_v2_model_status(
        &self,
        model_id: &str,
        status: &str,
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            model_id: &'a str,
            status: &'a str,
        }
        self.execute_empty(
            self.request(Method::POST, "v2/models/status")
                .json(&Body { model_id, status }),
        )
        .await
    }

    pub async fn get_active_preclose_signals(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/preclose"))
            .await
    }

    pub async fn get_active_preclose_candidates(&self) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/preclose-candidates"))
            .await
    }

    pub async fn get_preclose_candidates(
        &self,
        _limit: Option<usize>,
    ) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/preclose-candidates"))
            .await
    }

    pub async fn get_preclose_signals(
        &self,
        _limit: Option<usize>,
    ) -> Result<Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "signals/preclose"))
            .await
    }

    // ── Notifications ──

    pub async fn get_notifications(
        &self,
        limit: Option<usize>,
        _unread_only: bool,
    ) -> Result<Vec<NotificationHistoryItem>, ApiErrorResponse> {
        let mut path = "notifications?".to_string();
        if let Some(l) = limit {
            path.push_str(&format!("limit={l}"));
        }
        self.execute(self.request(Method::GET, &path)).await
    }

    pub async fn record_notification(
        &self,
        item: &NewNotificationHistoryItem,
    ) -> Result<NotificationHistoryItem, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "notifications").json(item))
            .await
    }

    pub async fn mark_notifications_read(
        &self,
        up_to_id: Option<u64>,
    ) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body {
            up_to_id: Option<u64>,
        }
        self.execute_empty(
            self.request(Method::POST, "notifications/read")
                .json(&Body { up_to_id }),
        )
        .await
    }

    pub async fn clear_notifications(&self) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::DELETE, "notifications"))
            .await
    }

    // ── Settings ──

    pub async fn get_server_settings(&self) -> Result<ServerSettingsDto, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "settings/server"))
            .await
    }

    pub async fn update_server_settings(
        &self,
        req: &ServerSettingsUpdate,
    ) -> Result<ConfigApplyResult, ApiErrorResponse> {
        self.execute(self.request(Method::PUT, "settings/server").json(req))
            .await
    }

    // ── Global fee schedule ──

    fn unwrap_api_data(response: Value) -> Result<Value, ApiErrorResponse> {
        if response["success"] == false {
            return Err(ApiErrorResponse::new(
                "FEE_SCHEDULE_ERROR",
                response["error"]
                    .as_str()
                    .unwrap_or("费用表操作失败")
                    .to_owned(),
                "",
            ));
        }
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    pub async fn instrument_specs(&self, action: &str) -> Result<Value, ApiErrorResponse> {
        let (method, path) = match action {
            "refresh" => (Method::POST, "instrument-specs/refresh"),
            "history" => (Method::GET, "instrument-specs/history"),
            _ => (Method::GET, "instrument-specs"),
        };
        Self::unwrap_api_data(self.execute(self.request(method, path)).await?)
    }

    pub async fn get_fee_schedule(&self) -> Result<Value, ApiErrorResponse> {
        let response: Value = self
            .execute(self.request(Method::GET, "trader/fee-schedule"))
            .await?;
        Self::unwrap_api_data(response)
    }

    pub async fn update_fee_schedule(
        &self,
        fees: &Value,
        source: Option<&str>,
    ) -> Result<Value, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            fees: &'a Value,
            source: Option<&'a str>,
        }
        // Fee updates are idempotent per version, but never retried blindly:
        // the fan-out already happened if the first response was lost.
        let response: Value = self
            .execute_with_retry(
                self.request(Method::PUT, "trader/fee-schedule")
                    .json(&Body { fees, source }),
                false,
                None,
            )
            .await?;
        Self::unwrap_api_data(response)
    }

    pub async fn get_holiday_calendar(&self) -> Result<Value, ApiErrorResponse> {
        let response: Value = self
            .execute(self.request(Method::GET, "trader/holiday-calendar"))
            .await?;
        Self::unwrap_api_data(response)
    }

    pub async fn update_holiday_calendar(
        &self,
        calendar: &Value,
        source: Option<&str>,
        apply: bool,
    ) -> Result<Value, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            calendar: &'a Value,
            source: Option<&'a str>,
            apply: bool,
        }
        let response: Value = self
            .execute_with_retry(
                self.request(Method::PUT, "trader/holiday-calendar")
                    .json(&Body {
                        calendar,
                        source,
                        apply,
                    }),
                false,
                None,
            )
            .await?;
        Self::unwrap_api_data(response)
    }

    pub async fn set_last_group(&self, group_id: Option<i64>) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body {
            group_id: Option<i64>,
        }
        self.execute_empty(
            self.request(Method::POST, "settings/last-group")
                .json(&Body { group_id }),
        )
        .await
    }

    pub async fn set_timeframes(&self, timeframes: &[String]) -> Result<(), ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body<'a> {
            timeframes: &'a [String],
        }
        self.execute_empty(
            self.request(Method::POST, "settings/timeframes")
                .json(&Body { timeframes }),
        )
        .await
    }

    pub async fn reset_config(&self) -> Result<ServerSettingsDto, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "settings/reset"))
            .await
    }

    // ── Admin ──

    pub async fn get_scheduler_status(&self) -> Result<SchedulerStatus, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "admin/runtime/status"))
            .await
    }

    pub async fn set_scheduler_running(
        &self,
        running: bool,
    ) -> Result<SchedulerStatus, ApiErrorResponse> {
        #[derive(Serialize)]
        struct Body {
            running: bool,
        }
        self.execute(
            self.request(Method::POST, "admin/runtime/scheduler")
                .json(&Body { running }),
        )
        .await
    }

    pub async fn restart_server(&self) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::POST, "admin/runtime/restart"))
            .await
    }

    pub async fn restart_bridge(&self) -> Result<(), ApiErrorResponse> {
        self.execute_empty(self.request(Method::POST, "admin/bridge/restart"))
            .await
    }

    pub async fn download_database_backup(
        &self,
        known: Option<&str>,
    ) -> Result<Option<(reqwest::Response, String)>, ApiErrorResponse> {
        let mut request = self
            .download_request(Method::GET, "admin/database-backup")
            .timeout(Duration::from_secs(1800))
            .query(&[("automatic", known.is_some())]);
        if let Some(stamps) = known {
            if self.credentials.get_token().is_empty() {
                return Ok(None);
            }
            request = request.query(&[("known", stamps)]);
        }
        let resp = request.send().await.map_err(|e| {
            ApiErrorResponse::new("BACKUP_DOWNLOAD_FAILED", format!("下载备份失败: {e}"), "")
        })?;

        require_current_server(&resp)?;
        if known.is_some() && resp.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.json::<ApiErrorResponse>().await.ok();
            let msg = err_body
                .map(|b| b.message)
                .unwrap_or_else(|| format!("备份接口返回错误: {status}"));
            return Err(ApiErrorResponse::new("BACKUP_ERROR", msg, ""));
        }

        let sha256 = resp
            .headers()
            .get("X-Backup-Sha256")
            .or_else(|| resp.headers().get("X-Database-SHA256"))
            .and_then(|v| v.to_str().ok())
            .filter(|sha| sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or_else(|| {
                ApiErrorResponse::new(
                    "BACKUP_CHECKSUM_MISSING",
                    "备份缺少有效的 SHA-256 校验值",
                    "",
                )
            })?
            .to_string();
        Ok(Some((resp, sha256)))
    }

    // ── Integrity ──

    pub async fn check_symbol_integrity(
        &self,
        symbol: &str,
    ) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, &format!("integrity?symbol={symbol}")))
            .await
    }

    pub async fn check_all_symbols_integrity(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "integrity")).await
    }

    pub async fn repair_symbol_integrity(
        &self,
        symbol: &str,
    ) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::POST, &format!("integrity/repair?symbol={symbol}")))
            .await
    }

    // ── Trader ──

    pub async fn trader_instance_request(
        &self,
        operation: &str,
        instance_id: Option<&str>,
        payload: Value,
    ) -> Result<Value, ApiErrorResponse> {
        if matches!(operation, "login" | "action") && instance_id.is_none() {
            return Err(ApiErrorResponse::new(
                "INVALID_INSTANCE",
                "交易操作必须指定策略实例",
                "",
            ));
        }
        let id = instance_id.unwrap_or("default");
        if id.is_empty()
            || id.len() > 80
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ApiErrorResponse::new(
                "INVALID_INSTANCE",
                "实例编号无效",
                "",
            ));
        }
        let (method, path) = match operation {
            "list" => (Method::GET, "trader/instances".into()),
            "overview" => {
                let mut url = "trader/instances/overview".to_owned();
                if let Some(ids) = payload["ids"].as_array() {
                    let list: Vec<&str> = ids
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 80
                                && s.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                        })
                        .collect();
                    if !list.is_empty() {
                        url = format!("{url}?ids={}", list.join(","));
                    }
                }
                (Method::GET, url)
            }
            "create" => (Method::POST, "trader/instances".into()),
            "snapshot" => (
                Method::GET,
                format!("trader/instances/{id}/snapshot?live=1"),
            ),
            "archive" => (Method::GET, format!("trader/instances/{id}/archive")),
            "connection" => (Method::GET, format!("trader/instances/{id}/connection")),
            "login" => (Method::POST, format!("trader/instances/{id}/login")),
            "orders" => (
                Method::GET,
                format!(
                    "trader/instances/{id}/orders?page={}&page_size={}",
                    payload["page"].as_u64().unwrap_or(1),
                    payload["page_size"].as_u64().unwrap_or(20)
                ),
            ),
            "action" => (Method::POST, format!("trader/instances/{id}/actions")),
            "market" => (Method::GET, "trader/instances/market".into()),
            "quote_route_switch" => (Method::POST, "trader/quote-route/switch".into()),
            "quote_route_release" => (Method::POST, "trader/quote-route/release".into()),
            "retracement_shadow" => (Method::GET, "trader/retracement-shadow".into()),
            "comparison" => (
                Method::GET,
                format!(
                    "trader/instances/comparison?from={}&to={}",
                    payload["from"]
                        .as_i64()
                        .unwrap_or_else(|| chrono::Utc::now().timestamp() - 30 * 86400),
                    payload["to"]
                        .as_i64()
                        .unwrap_or_else(|| chrono::Utc::now().timestamp())
                ),
            ),
            _ => {
                return Err(ApiErrorResponse::new(
                    "INVALID_OPERATION",
                    "实例操作无效",
                    "",
                ))
            }
        };
        let mut request = self.request(method.clone(), &path);
        if operation == "archive" {
            request = request.query(&payload);
        }
        // Creation is not retried automatically: the client may have missed a successful response.
        let response: Value = self
            .execute_with_retry(
                if method == Method::POST {
                    request.json(&payload)
                } else {
                    request
                },
                method == Method::GET,
                None,
            )
            .await?;
        if response["success"] == false {
            return Err(ApiErrorResponse::new(
                "INSTANCE_ERROR",
                response["error"].as_str().unwrap_or("实例操作失败"),
                "",
            ));
        }
        Ok(response.get("data").cloned().unwrap_or(response))
    }

    pub async fn get_trader_status(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "trader/status"))
            .await
    }

    pub async fn get_trader_snapshot(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "trader/snapshot"))
            .await
    }

    pub async fn get_execution_orders(
        &self,
        page: usize,
        page_size: usize,
    ) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(
            Method::GET,
            &format!(
                "trader/execution-orders?page={}&page_size={}",
                page.max(1),
                page_size.clamp(1, 100)
            ),
        ))
        .await
    }

    pub async fn get_trader_account(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "trader/account"))
            .await
    }

    pub async fn get_trader_positions(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "trader/positions"))
            .await
    }

    pub async fn get_condition_orders(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "trader/conditions"))
            .await
    }

    pub async fn cancel_condition_order(
        &self,
        id: &str,
    ) -> Result<serde_json::Value, ApiErrorResponse> {
        let req = serde_json::json!({ "id": id });
        self.execute(
            self.request(Method::POST, "trader/condition/cancel")
                .json(&req),
        )
        .await
    }

    pub async fn confirm_condition_order(
        &self,
        id: &str,
    ) -> Result<serde_json::Value, ApiErrorResponse> {
        let req = serde_json::json!({ "id": id });
        self.execute(
            self.request(Method::POST, "trader/condition/confirm")
                .json(&req),
        )
        .await
    }

    pub async fn update_trader_config(
        &self,
        cfg: &serde_json::Value,
    ) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "trader/config").json(cfg))
            .await
    }

    pub async fn emergency_cancel_all(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "trader/emergency/cancel-all"))
            .await
    }

    pub async fn emergency_close_all(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::POST, "trader/emergency/close-all"))
            .await
    }

    pub async fn get_trade_history(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "trader/history"))
            .await
    }

    pub async fn get_trade_statistics(&self) -> Result<serde_json::Value, ApiErrorResponse> {
        self.execute(self.request(Method::GET, "trader/statistics"))
            .await
    }
}
