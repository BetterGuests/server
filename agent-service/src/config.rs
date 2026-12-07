const MINIMUM_SECRET_LENGTH: usize = 32;

#[derive(Clone)]
pub struct Config {
    pub api_url: String,
    pub metadata_url: String,
    pub confirm_secret: String,
    pub service_secret: String,
}

impl Config {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let required = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("{name} must be set"))
        };
        let secret = |name: &str| {
            required(name).and_then(|value| {
                if value.len() < MINIMUM_SECRET_LENGTH {
                    Err(format!(
                        "{name} must be at least {MINIMUM_SECRET_LENGTH} characters"
                    ))
                } else {
                    Ok(value)
                }
            })
        };
        let public_url = required("API_PUBLIC_URL")?;
        Ok(Self {
            api_url: required("API_INTERNAL_URL")?
                .trim_end_matches('/')
                .to_owned(),
            metadata_url: format!(
                "{}/.well-known/oauth-protected-resource",
                public_url.trim_end_matches('/')
            ),
            confirm_secret: secret("AGENT_CONFIRM_SECRET")?,
            service_secret: secret("AGENT_SERVICE_SECRET")?,
        })
    }
}
