use serde::Serialize;
use subtle::ConstantTimeEq;
use worker::*;

const ALLOWED_METHODS: &str = "GET, OPTIONS";
const ALLOWED_HEADERS: &str = "Accept, Content-Type, X-RapidAPI-Key, X-RapidAPI-Host";

const PUBLIC_PATHS: [&str; 1] = ["/health"];

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    ok: bool,
    error: ErrorDetail<'a>,
}

#[derive(Serialize)]
struct ErrorDetail<'a> {
    code: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    param: Option<&'a str>,
}

pub fn error_response(status: u16, code: &str, message: &str) -> Result<Response> {
    error_response_with_param(status, code, message, None)
}

pub fn error_response_with_param(
    status: u16,
    code: &str,
    message: &str,
    param: Option<&str>,
) -> Result<Response> {
    Ok(Response::from_json(&ErrorEnvelope {
        ok: false,
        error: ErrorDetail {
            code,
            message,
            param,
        },
    })?
    .with_status(status))
}

fn method_not_allowed() -> Result<Response> {
    let mut response = error_response(
        405,
        "method_not_allowed",
        "Only GET and OPTIONS requests are allowed.",
    )?;
    response.headers_mut().set("Allow", ALLOWED_METHODS)?;
    Ok(response)
}

fn preflight(req: &Request) -> Result<Response> {
    if let Some(method) = req.headers().get("Access-Control-Request-Method")? {
        if method != "GET" {
            return method_not_allowed();
        }
    }

    if let Some(headers) = req.headers().get("Access-Control-Request-Headers")? {
        if !headers.split(',').all(|header| {
            ALLOWED_HEADERS
                .split(',')
                .any(|allowed| allowed.trim().eq_ignore_ascii_case(header.trim()))
        }) {
            return error_response(403, "forbidden", "Requested headers are not allowed.");
        }
    }

    let mut response = Response::empty()?.with_status(204);
    response.headers_mut().set("Allow", ALLOWED_METHODS)?;
    response
        .headers_mut()
        .set("Access-Control-Max-Age", "86400")?;
    Ok(response)
}

pub fn check_request(req: &Request, env: &Env) -> Result<Option<Response>> {
    match req.method() {
        Method::Options => return preflight(req).map(Some),
        Method::Get => {}
        _ => return method_not_allowed().map(Some),
    }

    if PUBLIC_PATHS.contains(&req.path().as_str()) {
        return Ok(None);
    }

    let secret = match env.secret("RAPIDAPI_PROXY_SECRET") {
        Ok(secret) if !secret.to_string().trim().is_empty() => secret.to_string(),
        _ => {
            return error_response(
                503,
                "service_unavailable",
                "The service is temporarily unavailable.",
            )
            .map(Some);
        }
    };

    let supplied_secret = req
        .headers()
        .get("X-RapidAPI-Proxy-Secret")?
        .unwrap_or_default();

    if !bool::from(secret.as_bytes().ct_eq(supplied_secret.as_bytes())) {
        return error_response(403, "forbidden", "Access denied.").map(Some);
    }

    Ok(None)
}

pub fn with_response_headers(mut response: Response) -> Result<Response> {
    let headers = response.headers_mut();
    for (name, value) in [
        ("Access-Control-Allow-Origin", "*"),
        ("Access-Control-Allow-Methods", ALLOWED_METHODS),
        ("Access-Control-Allow-Headers", ALLOWED_HEADERS),
        ("Access-Control-Expose-Headers", "Allow"),
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
        ("Referrer-Policy", "no-referrer"),
        ("Strict-Transport-Security", "max-age=31536000"),
        (
            "Content-Security-Policy",
            "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        headers.set(name, value)?;
    }
    Ok(response)
}
