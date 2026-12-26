//! Which certificates are believed.
//!
//! The certificate authorities are read from the system for every new
//! connection and forgotten right after the check. That costs a millisecond or
//! two per connection and brings two things: no memory in between, and a
//! provider that puts its own proxy in front, or changes that proxy's authority
//! after a wake-up, is understood without a restart.

use crate::files;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where the distributions keep all authorities in one file.
const SYSTEM: [&str; 6] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/cert.pem",
    "/etc/pki/tls/cacert.pem",
];
/// For images without any: the authorities that sign for `WatchFor`'s hosts.
const BUILT_IN: &[u8] = include_bytes!("roots.pem");
/// Most bytes read from one file of authorities. The usual ones have 220 KB.
const MOST: u64 = 2 << 20;

/// Whether this system has authorities of its own. Without them only the certificates of `WatchFor` can be judged.
pub fn on_this_system() -> bool {
    SYSTEM.iter().any(|path| Path::new(path).exists())
}

/// Checks a server's certificate against the authorities of this system.
#[derive(Debug)]
pub struct Trust {
    provider: Arc<CryptoProvider>,
    /// `SSL_CERT_FILE`: some providers put their proxy's authority there.
    extra: Option<PathBuf>,
}

impl Trust {
    /// `extra` is a file with authorities that count in addition to those of the system.
    pub fn new(provider: Arc<CryptoProvider>, extra: Option<PathBuf>) -> Self {
        Self { provider, extra }
    }

    /// The authorities that could have signed one of these certificates. All others are left
    /// out to save memory; the check itself is up to webpki.
    fn authorities(&self, shown: &[&CertificateDer<'_>]) -> RootCertStore {
        let mut store = RootCertStore::empty();
        let system = SYSTEM.iter().map(Path::new).find(|path| path.exists());
        if let Some(extra) = self.extra.as_deref().filter(|&extra| Some(extra) != system) {
            add_file(extra, shown, &mut store);
        }
        if !system.is_some_and(|path| add_file(path, shown, &mut store)) {
            add(BUILT_IN, shown, &mut store);
        }
        store
    }

    fn check(
        &self,
        roots: RootCertStore,
        end: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let verifier = WebPkiServerVerifier::builder_with_provider(roots.into(), self.provider.clone())
            .build()
            .map_err(|_| Error::InvalidCertificate(CertificateError::UnknownIssuer))?; // no authority fits
        let mut now = now;
        // A sandbox woken from an old snapshot may be days behind, and then a fresh certificate is "not valid yet".
        // The clock is what is wrong: authorities do not sign for the future. So the certificate is checked as of its
        // own first day. An expired one stays refused.
        for _ in 0..3 {
            match verifier.verify_server_cert(end, others, name, &[], now) {
                Err(Error::InvalidCertificate(CertificateError::NotValidYetContext { not_before, .. })) if not_before > now => now = not_before,
                result => return result,
            }
        }
        Err(Error::InvalidCertificate(CertificateError::NotValidYet))
    }
}

/// Adds what fits from a file. False if there is no usable file.
fn add_file(path: &Path, shown: &[&CertificateDer<'_>], store: &mut RootCertStore) -> bool {
    let Some(file) = files::open(path) else { return false };
    add(BufReader::with_capacity(4096, file.take(MOST)), shown, store)
}

/// Adds the authorities whose name appears in one of the shown certificates. Returns whether there were any at all.
fn add(pem: impl Read, shown: &[&CertificateDer<'_>], store: &mut RootCertStore) -> bool {
    let mut any = false;
    for certificate in CertificateDer::pem_reader_iter(pem) {
        // A broken entry is skipped. A file that cannot be read any further ends the loop, because the reader is at its end.
        let Ok(certificate) = certificate else { continue };
        if store.add(certificate).is_err() {
            continue;
        }
        any = true;
        let fits = store.roots.last().is_some_and(|root| shown.iter().any(|c| contains(c, &root.subject)));
        if !fits {
            store.roots.pop();
        }
    }
    any
}

fn contains(whole: &[u8], part: &[u8]) -> bool {
    !part.is_empty() && whole.windows(part.len()).any(|w| w == part)
}

impl ServerCertVerifier for Trust {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let shown: Vec<&CertificateDer<'_>> = std::iter::once(end).chain(others.iter().take(8)).collect();
        self.check(self.authorities(&shown), end, others, name, now)
    }

    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2 is not used".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, certificate, signature, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}
