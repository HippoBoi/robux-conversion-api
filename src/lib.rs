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
struct ApiResponse<T> {
    ok: bool,
    data: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<Meta>,
}

#[derive(Serialize)]
struct Meta {
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    source: &'static str,
}

impl Meta {
    fn rates(updated_at: &str) -> Self {
        Self {
            updated_at: Some(to_iso8601(updated_at)),
            source: "open.er-api.com",
        }
    }
}

#[derive(Serialize)]
struct RobuxRates {
    web_purchase_usd: f64,
    mobile_purchase_usd: f64,
    devex_payout_usd: f64,
}

#[derive(Serialize)]
struct RatesData {
    base: &'static str,
    robux_rates: RobuxRates,
    fiat_rates: HashMap<String, f64>,
}

#[derive(Serialize)]
struct Money {
    amount: f64,
    currency: String,
}

#[derive(Serialize)]
struct Premium {
    applied: bool,
    #[serde(rename = "type")]
    kind: &'static str,
    percent: u8,
}

#[derive(Serialize)]
struct ConvertData {
    input: Money,
    output: Money,
    usd_value: f64,
    platform: String,
    premium: Premium,
}

#[derive(Serialize)]
struct PackageItem {
    robux: u64,
    price_usd: f64,
    price_local: f64,
}

#[derive(Serialize)]
struct CostTotal {
    usd: f64,
    local: f64,
    currency: String,
}

#[derive(Serialize)]
struct PackagesData {
    target_robux: u64,
    currency: String,
    premium: Premium,
    total_robux_delivered: u64,
    total_cost: CostTotal,
    breakdown: Vec<PackageItem>,
}

#[derive(Serialize)]
struct MarketplaceFee {
    applied: bool,
    percent: u8,
    robux: u64,
}

#[derive(Serialize)]
struct ExchangeRate {
    base: &'static str,
    quote: String,
    rate: f64,
}

#[derive(Serialize)]
struct Payout {
    currency: String,
    usd: f64,
    local: f64,
    exchange_rate: ExchangeRate,
}

#[derive(Serialize)]
struct DevexData {
    robux_gross: u64,
    marketplace_fee: MarketplaceFee,
    robux_net: u64,
    eligible: bool,
    minimum_net_robux_required: u64,
    payout: Option<Payout>,
}

#[derive(Serialize)]
struct HealthData {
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

fn bad_request(
    code: &str,
    message: &str,
    param: &str,
) -> Result<Response> {
    security::error_response_with_param(400, code, message, Some(param))
}

fn not_found() -> Result<Response> {
    security::error_response(404, "not_found", "The requested endpoint does not exist.")
}

fn success<T: Serialize>(data: T) -> ApiResponse<T> {
    ApiResponse {
        ok: true,
        data,
        meta: None,
    }
}

fn success_with_rates<T: Serialize>(data: T, updated_at: &str) -> ApiResponse<T> {
    ApiResponse {
        ok: true,
        data,
        meta: Some(Meta::rates(updated_at)),
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn premium_effect(applied: bool, kind: &'static str) -> Premium {
    if applied {
        Premium {
            applied: true,
            kind,
            percent: 10,
        }
    } else {
        Premium {
            applied: false,
            kind: "none",
            percent: 0,
        }
    }
}

fn to_iso8601(input: &str) -> String {
    let parts: Vec<&str> = input.split_whitespace().collect();
    if parts.len() != 6 {
        return input.to_string();
    }

    let month = match parts[2].to_ascii_lowercase().as_str() {
        "jan" => "01",
        "feb" => "02",
        "mar" => "03",
        "apr" => "04",
        "may" => "05",
        "jun" => "06",
        "jul" => "07",
        "aug" => "08",
        "sep" => "09",
        "oct" => "10",
        "nov" => "11",
        "dec" => "12",
        _ => return input.to_string(),
    };

    let tz = parts[5];
    let tz = if tz.len() == 5 && (tz.starts_with('+') || tz.starts_with('-')) {
        format!("{}:{}", &tz[..3], &tz[3..])
    } else {
        tz.to_string()
    };

    format!("{}-{}-{}T{}{}", parts[3], month, parts[1], parts[4], tz)
}

#[event(scheduled)]
pub async fn scheduled(_event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    if let Err(e) = sync_fiat_rates(&env).await {
        console_error!("cron error: {:?}", e);
    } else {
        console_log!("cron success");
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

            Response::from_json(&success_with_rates(
                RatesData {
                    base: "USD",
                    robux_rates: RobuxRates {
                        web_purchase_usd: WEB_RATE_USD,
                        mobile_purchase_usd: MOBILE_RATE_USD,
                        devex_payout_usd: DEVEX_RATE_USD,
                    },
                    fiat_rates: filtered_rates,
                },
                &rates_data.time_last_update_utc,
            ))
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
                _ => {
                    return bad_request(
                        "invalid_amount",
                        "The 'amount' parameter must be a number greater than 0.",
                        "amount",
                    )
                }
            };

            let platform = query
                .get("platform")
                .map(|s| s.to_lowercase())
                .unwrap_or_else(|| "web".into());
            let is_premium = query.get("premium").map(|s| s == "true").unwrap_or(false);

            let base_rbx_price_usd = match platform.as_str() {
                "web" => WEB_RATE_USD,
                "mobile" => MOBILE_RATE_USD,
                _ => {
                    return bad_request(
                        "invalid_platform",
                        "Invalid platform. Use 'web' or 'mobile'.",
                        "platform",
                    )
                }
            };

            let rates_data = get_cached_rates(&ctx.env).await?;

            let (input, output, usd_value, premium) = if SUPPORTED_CURRENCIES
                .contains(&from.as_str())
                && to == "RBX"
            {
                let fiat_per_usd = rates_data.rates.get(&from).copied().unwrap_or(1.0);
                let amount_in_usd = amount / fiat_per_usd;
                let mut robux = amount_in_usd / base_rbx_price_usd;

                if is_premium {
                    robux *= 1.10;
                }

                (
                    Money {
                        amount,
                        currency: from.clone(),
                    },
                    Money {
                        amount: robux.round(),
                        currency: "RBX".into(),
                    },
                    round2(amount_in_usd),
                    premium_effect(is_premium, "bonus"),
                )
            } else if from == "RBX" && SUPPORTED_CURRENCIES.contains(&to.as_str()) {
                let fiat_per_usd = rates_data.rates.get(&to).copied().unwrap_or(1.0);
                let effective_rbx = if is_premium { amount / 1.10 } else { amount };
                let cost_in_usd = effective_rbx * base_rbx_price_usd;
                let cost_in_target = cost_in_usd * fiat_per_usd;

                (
                    Money {
                        amount,
                        currency: "RBX".into(),
                    },
                    Money {
                        amount: round2(cost_in_target),
                        currency: to.clone(),
                    },
                    round2(cost_in_usd),
                    premium_effect(is_premium, "discount"),
                )
            } else {
                return bad_request(
                    "unsupported_pair",
                    "Unsupported conversion pair. Use the format ?from=CLP&to=RBX or ?from=RBX&to=USD",
                    "from/to",
                );
            };

            Response::from_json(&success_with_rates(
                ConvertData {
                    input,
                    output,
                    usd_value,
                    platform,
                    premium,
                },
                &rates_data.time_last_update_utc,
            ))
        })
        .get_async("/v1/packages", |req, ctx| async move {
            let url = req.url()?;
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();

            let target_robux: u64 = match query.get("target_robux").and_then(|v| v.parse().ok()) {
                Some(val) if val > 0 && val <= 1_000_000 => val,
                _ => {
                    return bad_request(
                        "invalid_target_robux",
                        "The 'target_robux' parameter must be between 1 and 1,000,000.",
                        "target_robux",
                    )
                }
            };

            let currency = query
                .get("currency")
                .map(|s| s.to_uppercase())
                .unwrap_or_else(|| "USD".into());
            if !SUPPORTED_CURRENCIES.contains(&currency.as_str()) {
                return bad_request(
                    "unsupported_currency",
                    "Unsupported currency.",
                    "currency",
                );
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

            let mut remaining = target_robux;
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
                    selected_packages.push(PackageItem {
                        robux: effective_rbx,
                        price_usd,
                        price_local: round2(price_usd * fiat_per_usd),
                    });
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
                selected_packages.push(PackageItem {
                    robux: effective_min,
                    price_usd: min_price,
                    price_local: round2(min_price * fiat_per_usd),
                });
            }

            Response::from_json(&success_with_rates(
                PackagesData {
                    target_robux,
                    currency: currency.clone(),
                    premium: premium_effect(is_premium, "bonus"),
                    total_robux_delivered: total_robux,
                    total_cost: CostTotal {
                        usd: round2(total_usd),
                        local: round2(total_usd * fiat_per_usd),
                        currency,
                    },
                    breakdown: selected_packages,
                },
                &rates_data.time_last_update_utc,
            ))
        })
        .get_async("/v1/devex", |req, ctx| async move {
            let url = req.url()?;
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();

            let gross_robux: u64 = match query.get("robux").and_then(|v| v.parse().ok()) {
                Some(val) if val > 0 => val,
                _ => {
                    return bad_request(
                        "invalid_robux",
                        "The 'robux' parameter must be greater than 0.",
                        "robux",
                    )
                }
            };

            let currency = query
                .get("currency")
                .map(|s| s.to_uppercase())
                .unwrap_or_else(|| "USD".into());
            if !SUPPORTED_CURRENCIES.contains(&currency.as_str()) {
                return bad_request(
                    "unsupported_currency",
                    "Unsupported currency.",
                    "currency",
                );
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

            let payout = if is_eligible {
                Some(Payout {
                    currency: currency.clone(),
                    usd: round2(payout_usd),
                    local: round2(payout_local),
                    exchange_rate: ExchangeRate {
                        base: "USD",
                        quote: currency.clone(),
                        rate: fiat_per_usd,
                    },
                })
            } else {
                None
            };

            Response::from_json(&success_with_rates(
                DevexData {
                    robux_gross: gross_robux,
                    marketplace_fee: MarketplaceFee {
                        applied: apply_marketplace_tax,
                        percent: 30,
                        robux: marketplace_fee_rbx,
                    },
                    robux_net: net_robux,
                    eligible: is_eligible,
                    minimum_net_robux_required: DEVEX_MIN_RBX,
                    payout,
                },
                &rates_data.time_last_update_utc,
            ))
        })
        .get("/health", |_, _| {
            Response::from_json(&success(HealthData { status: "ok" }))
        })
        .or_else_any_method_async("/", |_req, _ctx| async move { not_found() })
        .or_else_any_method_async("/*path", |_req, _ctx| async move { not_found() })
        .run(req, env)
        .await
}
