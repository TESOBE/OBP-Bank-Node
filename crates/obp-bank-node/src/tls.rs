// Copyright (C) 2025-2026 TESOBE GmbH
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licensed under the GNU Affero General Public License v3 or later: see the LICENSE and NOTICE files.

//! TLS for every outgoing connection (HTTPS with reqwest, and AMQPS with lapin) uses the aws-lc-rs
//! crypto provider. It offers the hybrid post-quantum key exchange X25519MLKEM768 and tries it first,
//! so traffic recorded today cannot be decrypted later by a quantum computer. A server that does not
//! offer it gets the classical X25519 exchange instead.
//!
//! The ring provider is compiled in too, because lapin's TLS connector asks for it. With two providers
//! rustls cannot choose one by itself, so this module installs aws-lc-rs as the process default.

// Runs the install once, however many clients are built.
use std::sync::Once;

// Guards the one-time install.
static INSTALL_PROVIDER: Once = Once::new();

/// Install aws-lc-rs as the process's TLS crypto provider. Safe to call many times.
pub fn install_crypto_provider() {
    // Only the first call does anything.
    INSTALL_PROVIDER.call_once(|| {
        // Make aws-lc-rs, with its post-quantum key exchange first, the default for every TLS client.
        if rustls::crypto::aws_lc_rs::default_provider().install_default().is_err() {
            // Something installed a provider before us: say so, because it may lack the post-quantum exchange.
            tracing::warn!("a TLS crypto provider was already installed, so aws-lc-rs was not; the post-quantum key exchange may be missing");
        }
    });
}

/// A reqwest client builder, with the TLS crypto provider installed first. Build every HTTP client from this.
pub fn http_client_builder() -> reqwest::ClientBuilder {
    // The builder below uses the process default provider, so install it first.
    install_crypto_provider();
    // An ordinary builder; the caller sets its timeouts and builds it.
    reqwest::Client::builder()
}

#[cfg(test)]
mod tests {
    // The module under test.
    use super::*;

    // The process default provider tries the hybrid post-quantum key exchange first.
    #[test]
    fn default_provider_prefers_the_post_quantum_key_exchange() {
        // Install the provider, as main does.
        install_crypto_provider();
        // Read back the provider every TLS client will use.
        let provider = rustls::crypto::CryptoProvider::get_default().expect("a provider is installed");
        // The first key exchange group offered is the hybrid X25519 + ML-KEM-768 one.
        assert_eq!(provider.kx_groups[0].name(), rustls::NamedGroup::X25519MLKEM768);
    }
}
