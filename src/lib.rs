mod rates;
mod security;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use worker::*;

#[derive(Deserialize, Serialize, Clone)]
struct ExternalRatesResponse {
    result: String,
    time_last_update_utc: String,
    rates: HashMap<String, f64>,
}

#[derive(Serialize)]
struct RateResponse {
    rate: f64,
    pair: &'static str,
    basis: &'static str,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

const WEB_RATE_USD: f64 = 0.0125;
const MOBILE_RATE_USD: f64 = 0.01428;
const DEVEX_RATE_USD: f64 = 0.0035;
const DEVEX_MIN_RBX: u64 = 30_000;
const MARKETPLACE_FEE: f64 = 0.30;

const SUPPORTED_CURRENCIES: [&str; 10] = [
    "USD", "EUR", "GBP", "MXN", "CLP", "BRL", "ARS", "COP", "CAD", "AUD",
];

async fn get_cached_rates(env: &Env) -> Result<ExternalRatesResponse> {
    let kv = env.kv("FX_RATES")?;
    match kv.get("usd_rates").text().await? {
        Some(cached) => Ok(serde_json::from_str(&cached)?),
        None => sync_fiat_rates(env).await,
    }
}

async fn sync_fiat_rates(env: &Env) -> Result<ExternalRatesResponse> {
    let url = "https://open.er-api.com/v6/latest/USD";
    let req = Request::new(url, Method::Get)?;
    let mut res = Fetch::Request(req).send().await?;

    if res.status_code() != 200 {
        return Err(Error::RustError("failed to fetch external api".into()));
    }

    let data: ExternalRatesResponse = res.json().await?;
    let json_string = serde_json::to_string(&data)?;

    let kv = env.kv("FX_RATES")?;
    kv.put("usd_rates", json_string)?.execute().await?;

    Ok(data)
}

fn bad_request(message: &str) -> Result<Response> {
    let res = Response::from_json(&serde_json::json!({
        "error": "bad_request",
        "message": message
    }))?;
    Ok(res.with_status(400))
}

#[event(scheduled)]
pub async fn scheduled(_event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    if let Err(e) = sync_fiat_rates(&env).await {
        console_error!("cron error: {:?}", e);
    } else {
        console_log!("cron success");
    }
}

fn rate_payload() -> RateResponse {
    RateResponse {
        rate: rates::USD_PER_RBX,
        pair: "RBX/USD",
        basis: "devex-standard",
    }
}

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: worker::Context) -> Result<Response> {
    let response = match handle_request(req, env).await {
        Ok(response) => response,
        Err(_) => {
            console_error!("request handling failed");
            security::error_response(500, "internal_server_error", "An internal error occurred.")?
        }
    };

    security::with_response_headers(response)
}

async fn handle_request(req: Request, env: Env) -> Result<Response> {
    if let Some(response) = security::check_request(&req, &env)? {
        return Ok(response);
    }

    Router::new()
        .get_async("/v1/rates", |_req, ctx| async move {
            let rates_data = get_cached_rates(&ctx.env).await?;
            let filtered_rates: HashMap<String, f64> = rates_data
                .rates
                .into_iter()
                .filter(|(k, _)| SUPPORTED_CURRENCIES.contains(&k.as_str()))
                .collect();

            Response::from_json(&serde_json::json!({
                "base": "USD",
                "robux_rates": {
                    "web_purchase_usd": WEB_RATE_USD,
                    "mobile_purchase_usd": MOBILE_RATE_USD,
                    "devex_payout_usd": DEVEX_RATE_USD
                },
                "fiat_rates": filtered_rates,
                "updated_at": rates_data.time_last_update_utc
            }))
        })
        .get_async("/v1/convert", |req, ctx| async move {
            let url = req.url()?;
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();

            let from = query
                .get("from")
                .map(|s| s.to_uppercase())
                .unwrap_or_default();
            let to = query
                .get("to")
                .map(|s| s.to_uppercase())
                .unwrap_or_default();
            let amount: f64 = match query.get("amount").and_then(|v| v.parse().ok()) {
                Some(val) if val > 0.0 => val,
                _ => return bad_request("The 'amount' parameter must be a number greater than 0."),
            };

            let platform = query
                .get("platform")
                .map(|s| s.to_lowercase())
                .unwrap_or_else(|| "web".into());
            let is_premium = query.get("premium").map(|s| s == "true").unwrap_or(false);

            let base_rbx_price_usd = match platform.as_str() {
                "web" => WEB_RATE_USD,
                "mobile" => MOBILE_RATE_USD,
                _ => return bad_request("Invalid platform. Use 'web' or 'mobile'."),
            };

            let rates_data = get_cached_rates(&ctx.env).await?;

            if SUPPORTED_CURRENCIES.contains(&from.as_str()) && to == "RBX" {
                let fiat_per_usd = rates_data.rates.get(&from).copied().unwrap_or(1.0);
                let amount_in_usd = amount / fiat_per_usd;
                let mut robux = amount_in_usd / base_rbx_price_usd;

                if is_premium {
                    robux *= 1.10;
                }

                return Response::from_json(&serde_json::json!({
                    "from": from,
                    "to": "RBX",
                    "amount_input": amount,
                    "platform": platform,
                    "premium_bonus_applied": is_premium,
                    "robux_estimated": robux.round() as u64,
                    "usd_equivalent": (amount_in_usd * 100.0).round() / 100.0,
                    "updated_at": rates_data.time_last_update_utc
                }));
            }

            if from == "RBX" && SUPPORTED_CURRENCIES.contains(&to.as_str()) {
                let fiat_per_usd = rates_data.rates.get(&to).copied().unwrap_or(1.0);
                let effective_rbx = if is_premium { amount / 1.10 } else { amount };
                let cost_in_usd = effective_rbx * base_rbx_price_usd;
                let cost_in_target = cost_in_usd * fiat_per_usd;

                return Response::from_json(&serde_json::json!({
                    "from": "RBX",
                    "to": to,
                    "robux_input": amount as u64,
                    "platform": platform,
                    "premium_discount_applied": is_premium,
                    "estimated_cost": (cost_in_target * 100.0).round() / 100.0,
                    "usd_equivalent": (cost_in_usd * 100.0).round() / 100.0,
                    "updated_at": rates_data.time_last_update_utc
                }));
            }

            bad_request(
                "Unsupported conversion pair. Use the format ?from=CLP&to=RBX or ?from=RBX&to=USD",
            )
        })
        .get_async("/v1/packages", |req, ctx| async move {
            let url = req.url()?;
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();

            let mut remaining: u64 = match query.get("target_robux").and_then(|v| v.parse().ok()) {
                Some(val) if val > 0 && val <= 1_000_000 => val,
                _ => {
                    return bad_request(
                        "The 'target_robux' parameter must be between 1 and 1,000,000.",
                    )
                }
            };

            let currency = query
                .get("currency")
                .map(|s| s.to_uppercase())
                .unwrap_or_else(|| "USD".into());
            if !SUPPORTED_CURRENCIES.contains(&currency.as_str()) {
                return bad_request("Unsupported currency.");
            }

            let is_premium = query.get("premium").map(|s| s == "true").unwrap_or(false);

            let catalog: [(u64, f64); 6] = [
                (10000, 99.99),
                (4500, 49.99),
                (1700, 19.99),
                (800, 9.99),
                (400, 4.99),
                (80, 0.99),
            ];

            let rates_data = get_cached_rates(&ctx.env).await?;
            let fiat_per_usd = rates_data.rates.get(&currency).copied().unwrap_or(1.0);

            let mut selected_packages = Vec::new();
            let mut total_robux = 0;
            let mut total_usd = 0.0;

            for (base_rbx, price_usd) in catalog {
                let effective_rbx = if is_premium {
                    (base_rbx as f64 * 1.10).round() as u64
                } else {
                    base_rbx
                };

                while remaining >= effective_rbx {
                    remaining -= effective_rbx;
                    total_robux += effective_rbx;
                    total_usd += price_usd;
                    selected_packages.push(serde_json::json!({
                        "package_robux": effective_rbx,
                        "price_usd": price_usd
                    }));
                }
            }

            if remaining > 0 {
                let (min_rbx, min_price) = catalog[5];
                let effective_min = if is_premium {
                    (min_rbx as f64 * 1.10).round() as u64
                } else {
                    min_rbx
                };
                total_robux += effective_min;
                total_usd += min_price;
                selected_packages.push(serde_json::json!({
                    "package_robux": effective_min,
                    "price_usd": min_price
                }));
            }

            Response::from_json(&serde_json::json!({
                "currency": currency,
                "premium_applied": is_premium,
                "total_robux_delivered": total_robux,
                "total_cost_usd": (total_usd * 100.0).round() / 100.0,
                "total_cost_local": (total_usd * fiat_per_usd * 100.0).round() / 100.0,
                "packages_count": selected_packages.len(),
                "breakdown": selected_packages
            }))
        })
        .get_async("/v1/devex", |req, ctx| async move {
            let url = req.url()?;
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();

            let gross_robux: u64 = match query.get("robux").and_then(|v| v.parse().ok()) {
                Some(val) if val > 0 => val,
                _ => return bad_request("The 'robux' parameter must be greater than 0."),
            };

            let currency = query
                .get("currency")
                .map(|s| s.to_uppercase())
                .unwrap_or_else(|| "USD".into());
            if !SUPPORTED_CURRENCIES.contains(&currency.as_str()) {
                return bad_request("Unsupported currency.");
            }

            let apply_marketplace_tax = query
                .get("deduct_marketplace_fee")
                .map(|s| s == "true")
                .unwrap_or(true);

            let marketplace_fee_rbx = if apply_marketplace_tax {
                (gross_robux as f64 * MARKETPLACE_FEE).round() as u64
            } else {
                0
            };

            let net_robux = gross_robux - marketplace_fee_rbx;
            let is_eligible = net_robux >= DEVEX_MIN_RBX;

            let payout_usd = net_robux as f64 * DEVEX_RATE_USD;
            let rates_data = get_cached_rates(&ctx.env).await?;
            let fiat_per_usd = rates_data.rates.get(&currency).copied().unwrap_or(1.0);
            let payout_local = payout_usd * fiat_per_usd;

            Response::from_json(&serde_json::json!({
                "robux_gross": gross_robux,
                "marketplace_fee_30pct": marketplace_fee_rbx,
                "robux_net": net_robux,
                "devex_eligible": is_eligible,
                "minimum_required_robux": DEVEX_MIN_RBX,
                "payout": {
                    "currency": currency,
                    "usd_amount": (payout_usd * 100.0).round() / 100.0,
                    "local_amount": (payout_local * 100.0).round() / 100.0,
                    "exchange_rate_used": fiat_per_usd
                },
                "updated_at": rates_data.time_last_update_utc
            }))
        })
        .get("/rate", |_, _| Response::from_json(&rate_payload()))
        .get("/health", |_, _| {
            Response::from_json(&HealthResponse { status: "ok" })
        })
        .run(req, env)
        .await
}
