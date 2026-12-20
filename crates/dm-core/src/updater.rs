//! Validation for the opt-in Tauri signed-updater scaffold. This is not an
//! updater implementation and does not verify signatures or download artifacts.
use serde_json::Value;

/// Fail closed unless a distributor explicitly configures HTTPS, a public key,
/// signed-version binding and no downgrade or insecure transport overrides.
/// Keep the allowed configuration intentionally small until reviewed.
pub fn validate_signed_updater(value: &Value) -> Result<(), &'static str> {
    let obj = value
        .as_object()
        .ok_or("missing signed updater configuration")?;
    if obj.keys().any(|key| {
        !matches!(
            key.as_str(),
            "pubkey" | "endpoints" | "requireSignedVersion" | "allowDowngrades"
        )
    }) {
        return Err("unsupported updater configuration key");
    }
    if obj.get("requireSignedVersion") != Some(&Value::Bool(true))
        || obj.get("allowDowngrades") != Some(&Value::Bool(false))
    {
        return Err("signed versions must be required and downgrades disabled");
    }
    let key = obj
        .get("pubkey")
        .and_then(Value::as_str)
        .filter(|v| (40..=4096).contains(&v.len()) && v.trim() == *v)
        .ok_or("missing or invalid updater public key")?;
    if key.contains("REPLACE") {
        return Err("placeholder public key");
    }
    let endpoints = obj
        .get("endpoints")
        .and_then(Value::as_array)
        .filter(|v| !v.is_empty() && v.len() <= 3)
        .ok_or("missing updater endpoints")?;
    for endpoint in endpoints {
        let raw = endpoint
            .as_str()
            .filter(|s| s.len() <= 2048)
            .ok_or("invalid updater endpoint")?;
        let parsed = url::Url::parse(raw).map_err(|_| "invalid updater endpoint")?;
        if parsed.scheme() != "https"
            || parsed.host().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.fragment().is_some()
            || parsed.port() == Some(0)
        {
            return Err("updater endpoint must be credential-free HTTPS");
        }
    }
    Ok(())
}
