mod clerk;
mod layer;
mod names;
mod service;
mod verifier;

pub use clerk::{AccountSignIn, ClerkError, ClerkUsers, PublicProfile, public_name};
pub use layer::{Authenticator, optional_sign_in, require_sign_in};
pub use names::{NameFetcher, NamingProvisioner};
pub use service::{
    AccountProvisioner, AgentTokens, AuthError, AuthService, BanChecker, DeletionChecker,
    is_agent_token,
};
pub use verifier::{ClerkConfig, ClerkIdentity, ClerkTokenVerifier, TokenVerifier};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
