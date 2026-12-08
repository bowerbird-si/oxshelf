use axum::{extract::Request, http::HeaderMap, middleware::Next, response::Response};
use laravel::{Application, config::Env, foundation::LogGuard};
use opentelemetry::{KeyValue, global, propagation::Extractor};
use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    propagation::TraceContextPropagator,
    resource::TelemetryResourceDetector,
    trace::{Sampler, SdkTracerProvider},
};
use oxshelf_core::config::{OtelConfig, OtelSampler, OxShelfConfig};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use std::{collections::HashMap, io, sync::Arc, time::Duration};
use tracing::{Instrument, field::Empty};
use tracing_opentelemetry::OpenTelemetrySpanExt;

const DEFAULT_OTLP_TIMEOUT: Duration = Duration::from_secs(10);

/// Installs Laravel logging and optional OTLP tracing. Keep the guard until the
/// server has finished draining requests so it can flush the remaining spans.
///
/// ```no_run
/// let config = oxshelf_core::config::OxShelfConfig::load(".env")?;
/// let _guard = oxshelf::init_telemetry(&config)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn init_telemetry(config: &OxShelfConfig) -> Result<LogGuard, Box<dyn std::error::Error>> {
    let otel = config.otel();
    let provider = build_tracer_provider(config)?;
    let data_dir = std::env::var_os("OXSHELF_DATA_DIR").filter(|value| !value.is_empty());
    let mut provider = provider;
    let app = Application::configure()
        .replace_env(logging_env(config))
        .with_config(move |config, _| {
            if let Some(data_dir) = data_dir {
                config.app.base_path = data_dir.into();
            }
        })
        .with_logging(move |logging, _| {
            if let Some(provider) = provider.take() {
                logging.tracer_provider(provider);
            }
        })
        .try_create()?;
    let guard = app.init_logging()?;
    if otel.endpoint.is_some() {
        global::set_text_map_propagator(TraceContextPropagator::new());
    }
    Ok(guard)
}

fn otlp_timeout(config: &OxShelfConfig) -> Duration {
    for key in ["OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "OTEL_EXPORTER_OTLP_TIMEOUT"] {
        if let Some(ms) = config
            .get(key)
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
        {
            return Duration::from_millis(ms);
        }
    }
    DEFAULT_OTLP_TIMEOUT
}

fn build_otlp_http_client(
    timeout: Duration,
) -> Result<reqwest::blocking::Client, Box<dyn std::error::Error>> {
    // Build on a dedicated OS thread so creating a blocking client is safe inside Tokio.
    let client = std::thread::Builder::new()
        .name("oxshelf-otlp-client".to_owned())
        .spawn(move || {
            reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(timeout)
                .build()
        })?
        .join()
        .map_err(|_| io::Error::other("OTLP HTTP client initializer panicked"))??;
    Ok(client)
}

fn otel_resource(otel: &OtelConfig) -> Resource {
    let attributes = otel
        .resource_attributes
        .iter()
        .map(|(key, value)| KeyValue::new(key.clone(), value.clone()));
    Resource::builder_empty()
        .with_detector(Box::new(TelemetryResourceDetector))
        .with_attributes(attributes)
        .with_service_name(otel.service_name.clone())
        .build()
}

fn otel_sampler(otel: &OtelConfig) -> Sampler {
    match otel.sampler {
        OtelSampler::AlwaysOn => Sampler::AlwaysOn,
        OtelSampler::AlwaysOff => Sampler::AlwaysOff,
        OtelSampler::TraceIdRatio => Sampler::TraceIdRatioBased(otel.sampler_ratio),
        OtelSampler::ParentBasedAlwaysOn => Sampler::ParentBased(Box::new(Sampler::AlwaysOn)),
        OtelSampler::ParentBasedAlwaysOff => Sampler::ParentBased(Box::new(Sampler::AlwaysOff)),
        OtelSampler::ParentBasedTraceIdRatio => {
            Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(otel.sampler_ratio)))
        }
    }
}

fn build_tracer_provider(
    config: &OxShelfConfig,
) -> Result<Option<SdkTracerProvider>, Box<dyn std::error::Error>> {
    let otel = config.otel();
    let Some(endpoint) = &otel.endpoint else {
        return Ok(None);
    };
    let timeout = otlp_timeout(config);
    let http_client = build_otlp_http_client(timeout)?;
    // `with_headers` percent-decodes values, so preserve literal `%` bytes in secrets.
    let headers: HashMap<String, String> = otel
        .headers()
        .map(|(name, value)| (name.to_owned(), value.replace('%', "%25")))
        .collect();
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(http_client)
        .with_endpoint(endpoint.as_str())
        .with_headers(headers)
        .with_timeout(timeout)
        .build()?;
    Ok(Some(
        SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(otel_resource(otel))
            .with_sampler(otel_sampler(otel))
            .build(),
    ))
}

fn logging_env(config: &OxShelfConfig) -> Env {
    let mut vars: Vec<(&str, String)> = ["APP_ENV", "APP_NAME", "LOG_LEVEL", "LOG_CHANNEL", "LOG_FORMAT"]
        .into_iter()
        .filter_map(|key| config.get(key).map(|value| (key, value.to_owned())))
        .collect();
    let otel = config.otel();
    if let Some(endpoint) = &otel.endpoint {
        vars.extend([
            ("OTEL_SDK_DISABLED", "false".to_owned()),
            ("OTEL_TRACES_EXPORTER", "otlp".to_owned()),
            ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", endpoint.to_string()),
            ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", encode_pairs(otel.headers())),
            ("OTEL_SERVICE_NAME", otel.service_name.clone()),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                encode_pairs(
                    otel.resource_attributes
                        .iter()
                        .map(|(key, value)| (key.as_str(), value.as_str())),
                ),
            ),
            ("OTEL_TRACES_SAMPLER", otel.sampler.as_str().to_owned()),
            ("OTEL_TRACES_SAMPLER_ARG", otel.sampler_ratio.to_string()),
        ]);
    } else {
        vars.push(("OTEL_SDK_DISABLED", "true".to_owned()));
    }
    Env::from_iter(vars)
}

fn encode_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    pairs
        .into_iter()
        .map(|(name, value)| format!("{name}={}", utf8_percent_encode(value, NON_ALPHANUMERIC)))
        .collect::<Vec<_>>()
        .join(",")
}

struct TraceHeaders<'a>(&'a HeaderMap);

impl Extractor for TraceHeaders<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        match key {
            "traceparent" | "tracestate" => self.0.get(key)?.to_str().ok(),
            _ => None,
        }
    }

    fn keys(&self) -> Vec<&str> {
        ["traceparent", "tracestate"]
            .into_iter()
            .filter(|key| self.0.contains_key(*key))
            .collect()
    }
}

pub(crate) async fn trace_request(status_path: Arc<str>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path == status_path.as_ref() {
        return next.run(request).await;
    }
    let mount = status_path.strip_suffix("/status").unwrap_or_default();
    let path = safe_path(mount, path);
    let span = tracing::info_span!(
        parent: None,
        "http.request",
        otel.kind = "server",
        http.request.method = request.method().as_str(),
        url.path = path.as_ref(),
        http.response.status_code = Empty,
        otel.status_code = Empty,
    );
    if !span.is_disabled() {
        let parent = global::get_text_map_propagator(|propagator| {
            propagator.extract(&TraceHeaders(request.headers()))
        });
        let _ = span.set_parent(parent);
    }
    let response = next.run(request).instrument(span.clone()).await;
    span.record("http.response.status_code", i64::from(response.status().as_u16()));
    if response.status().is_server_error() {
        span.record("otel.status_code", "ERROR");
    }
    response
}

fn safe_path<'a>(mount: &str, path: &'a str) -> std::borrow::Cow<'a, str> {
    // Match encoded spellings of these route prefixes too, but keep the
    // original URI path for routes that do not carry a credential.
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
    if let Some(relative) = decoded.strip_prefix(mount) {
        for prefix in [
            "/password/reset/",
            "/register/invite/",
            "/register/confirm/",
            "/oauth/approve/",
        ] {
            if relative.starts_with(prefix) {
                return format!("{mount}{prefix}{{redacted}}").into();
            }
        }
    }
    path.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, http::StatusCode, middleware, routing::get};
    use opentelemetry::{
        Value,
        trace::{SpanKind, Status, TracerProvider},
    };
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
    use tower::ServiceExt;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::prelude::*;

    #[tokio::test]
    async fn request_spans_propagate_trace_context_without_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        global::set_text_map_propagator(TraceContextPropagator::new());
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let subscriber = tracing_subscriber::registry().with(
            tracing_opentelemetry::layer()
                .with_tracer(provider.tracer("test"))
                .with_location(false)
                .with_threads(false)
                .with_tracked_inactivity(false),
        );
        let router = Router::new()
            .route("/wiki/pages", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }))
            .route("/wiki/status", get(|| async { StatusCode::OK }))
            .layer(middleware::from_fn(|request, next| {
                trace_request(Arc::from("/wiki/status"), request, next)
            }));
        async {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/wiki/pages?keyword=query-secret")
                        .header(
                            "traceparent",
                            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
                        )
                        .header("tracestate", "vendor=fromparent")
                        .header("cookie", "session=cookie-secret")
                        .header("authorization", "Bearer auth-secret")
                        .header("baggage", "secret=baggage-secret")
                        .body(Body::from("body-secret"))?,
                )
                .await?;
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let probe = router
                .oneshot(
                    Request::builder()
                        .uri("/wiki/status?probe=x")
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(probe.status(), StatusCode::OK);
            Ok::<_, Box<dyn std::error::Error>>(())
        }
        .with_subscriber(subscriber)
        .await?;
        let spans = exporter.get_finished_spans()?;
        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.span_kind, SpanKind::Server);
        assert!(matches!(span.status, Status::Error { .. }));
        assert_eq!(span.parent_span_id.to_string(), "00f067aa0ba902b7");
        assert_eq!(
            span.span_context.trace_id().to_string(),
            "4bf92f3577b34da6a3ce929d0e0e4736"
        );
        assert_eq!(span.span_context.trace_state().get("vendor"), Some("fromparent"));
        for (key, value) in [
            ("http.request.method", Value::from("GET")),
            ("url.path", Value::from("/wiki/pages")),
            ("http.response.status_code", Value::I64(500)),
        ] {
            assert_eq!(
                span.attributes
                    .iter()
                    .find(|kv| kv.key.as_str() == key)
                    .map(|kv| &kv.value),
                Some(&value)
            );
        }
        let recorded = format!("{span:?}");
        for secret in [
            "query-secret",
            "cookie-secret",
            "auth-secret",
            "baggage-secret",
            "body-secret",
        ] {
            assert!(!recorded.contains(secret));
        }
        Ok(())
    }

    #[test]
    fn credentials_in_auth_path_segments_are_redacted() {
        for prefix in [
            "/password/reset/",
            "/register/invite/",
            "/register/confirm/",
            "/oauth/approve/",
        ] {
            assert_eq!(
                safe_path("/wiki", &format!("/wiki{prefix}secret")),
                format!("/wiki{prefix}{{redacted}}")
            );
        }
        assert_eq!(
            safe_path("/wiki", "/wiki/%70assword/reset/secret"),
            "/wiki/password/reset/{redacted}"
        );
    }

    #[test]
    fn laravel_receives_normalized_settings_and_explicit_disable() -> Result<(), Box<dyn std::error::Error>> {
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318"),
            ("OTEL_SERVICE_NAME", "My Wiki"),
            ("OTEL_EXPORTER_OTLP_HEADERS", "x-test=one%2Ctwo%2521"),
            ("OTEL_RESOURCE_ATTRIBUTES", "service.version=v1"),
            ("OTEL_TRACES_SAMPLER", "traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "0.5"),
        ])?;
        let app = Application::configure()
            .replace_env(logging_env(&config))
            .try_create()?;
        let otel = &app.config().opentelemetry;
        assert_eq!(otel.endpoint.as_deref(), Some("http://localhost:4318/v1/traces"));
        assert_eq!(otel.service_name.as_deref(), Some("My Wiki"));
        assert_eq!(otel.headers["x-test"], "one,two%21");
        assert_eq!(otel.resource_attributes["service.version"], "v1");
        assert_eq!(
            otel.sampler,
            laravel::config::opentelemetry::Sampler::TraceIdRatio(0.5)
        );

        let disabled = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
        assert_eq!(
            logging_env(&disabled).get::<bool>("OTEL_SDK_DISABLED"),
            Some(true)
        );
        let from_resource = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318"),
            ("OTEL_RESOURCE_ATTRIBUTES", "service.name=wiki-prod"),
        ])?;
        assert_eq!(from_resource.otel().service_name, "wiki-prod");
        assert_eq!(
            logging_env(&from_resource).get::<String>("OTEL_SERVICE_NAME"),
            Some("wiki-prod".to_owned())
        );
        Ok(())
    }

    #[test]
    fn otlp_exporter_rejects_redirects_and_never_forwards_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        use opentelemetry::trace::Tracer;
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::atomic::{AtomicBool, Ordering},
        };

        for status in ["307 Temporary Redirect", "308 Permanent Redirect"] {
            let origin = TcpListener::bind("127.0.0.1:0")?;
            let origin_addr = origin.local_addr()?;
            let target = TcpListener::bind("127.0.0.1:0")?;
            let target_addr = target.local_addr()?;
            target.set_nonblocking(true)?;

            let target_hit = Arc::new(AtomicBool::new(false));
            let target_hit_thread = target_hit.clone();
            let stop_target = Arc::new(AtomicBool::new(false));
            let stop_target_thread = stop_target.clone();
            let target_handle = std::thread::spawn(move || {
                while !stop_target_thread.load(Ordering::Relaxed) {
                    if let Ok((mut stream, _)) = target.accept() {
                        target_hit_thread.store(true, Ordering::SeqCst);
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            });

            let origin_saw_key = Arc::new(AtomicBool::new(false));
            let origin_saw_key_thread = origin_saw_key.clone();
            let location = format!("http://{target_addr}/v1/traces");
            origin.set_nonblocking(true)?;
            let origin_handle = std::thread::spawn(move || -> io::Result<()> {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match origin.accept() {
                        Ok((stream, _)) => break stream,
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            if std::time::Instant::now() >= deadline {
                                return Err(io::Error::new(
                                    io::ErrorKind::TimedOut,
                                    "timed out waiting for OTLP export request",
                                ));
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(err) => return Err(err),
                    }
                };
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf)?;
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                if req.contains("x-api-key: top-secret") {
                    origin_saw_key_thread.store(true, Ordering::SeqCst);
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(response.as_bytes())?;
                Ok(())
            });

            let endpoint = format!("http://{origin_addr}");
            let config = OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint.as_str()),
                ("OTEL_EXPORTER_OTLP_HEADERS", "x-api-key=top-secret"),
                ("OTEL_EXPORTER_OTLP_TIMEOUT", "2000"),
            ])?;
            let provider = build_tracer_provider(&config)?
                .ok_or_else(|| io::Error::other("expected configured tracer provider"))?;
            {
                let tracer = provider.tracer("test");
                let _span = tracer.start("redirect-check");
            }
            let _ = provider.force_flush();
            let _ = provider.shutdown();

            origin_handle
                .join()
                .map_err(|_| io::Error::other("origin thread panicked"))??;
            std::thread::sleep(Duration::from_millis(100));
            stop_target.store(true, Ordering::Relaxed);
            target_handle
                .join()
                .map_err(|_| io::Error::other("target thread panicked"))?;

            assert!(origin_saw_key.load(Ordering::SeqCst));
            assert!(
                !target_hit.load(Ordering::SeqCst),
                "OTLP redirect ({status}) must never forward requests or credentials"
            );
        }
        Ok(())
    }
}
