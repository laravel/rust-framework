//! The process's TLS crypto provider.

pub fn install_crypto_provider() {
    // Reqwest is built without a provider of its own, so the provider is chosen here by the `ring` and `aws-lc-rs`
    // features. Building any reqwest client without one panics, even for plain HTTP...
    // With neither feature, the application installs its own provider before it starts.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[cfg(feature = "aws-lc-rs")]
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        #[cfg(all(feature = "ring", not(feature = "aws-lc-rs")))]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}
