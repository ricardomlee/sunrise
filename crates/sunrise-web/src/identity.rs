//! A named desktop uses its own DNS origin. Neither the Web host nor the
//! viewer needs the DNS provider credentials used to publish this PEM.
use anyhow::{Context, Result, ensure};
use std::{fs, net::IpAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};
use x509_parser::{extensions::GeneralName, prelude::*};

#[derive(Clone)]
pub struct Site {
    pub name: String,
    pub root: PathBuf,
}

impl Site {
    pub fn new(name: &str) -> Result<Self> {
        ensure!(
            name.len() <= 253
                && name.contains('.')
                && name.parse::<IpAddr>().is_err()
                && name.split('.').all(|s| (1..=63).contains(&s.len())
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'))
                && name
                    .rsplit('.')
                    .next()
                    .unwrap()
                    .bytes()
                    .any(|b| b.is_ascii_lowercase()),
            "use a lowercase DNS hostname without scheme or port"
        );
        let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA")?)
            .join("Sunrise")
            .join(name);
        Ok(Self {
            name: name.to_owned(),
            root,
        })
    }

    pub fn authority(&self, port: u16) -> String {
        format!("{}:{port}", self.name)
    }

    fn read(&self) -> Result<Vec<u8>> {
        let path = self.root.join("tls.pem");
        ensure!(
            fs::metadata(&path)?.len() <= 128 * 1024,
            "oversized TLS bundle"
        );
        fs::read(path).context("read TLS bundle")
    }

    fn parse(&self, pem: &[u8]) -> Result<TlsAcceptor> {
        let chain = CertificateDer::pem_slice_iter(pem).collect::<Result<Vec<_>, _>>()?;
        let key = PrivateKeyDer::from_pem_slice(pem)?;
        let leaf = chain.first().context("empty certificate chain")?;
        let (_, cert) = X509Certificate::from_der(leaf.as_ref())
            .map_err(|_| anyhow::anyhow!("invalid certificate"))?;
        ensure!(cert.validity().is_valid(), "expired or future certificate");
        ensure!(cert.subject_alternative_name()?.is_some_and(|san|
            san.value.general_names.iter().any(|n| matches!(n,GeneralName::DNSName(name) if name.eq_ignore_ascii_case(&self.name)))),
            "certificate does not cover the exact desktop hostname");
        Ok(TlsAcceptor::from(Arc::new(
            ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(chain, key)?,
        )))
    }

    // A replacement only changes new handshakes. Existing DTLS, HTTPS and
    // companion connections never see a restart at renewal time.
    pub fn watch(self) -> Result<tokio::sync::watch::Receiver<TlsAcceptor>> {
        let mut last = self.read()?;
        let (tx, rx) = tokio::sync::watch::channel(self.parse(&last)?);
        tokio::spawn(async move {
            let mut warned = false;
            loop {
                tokio::select! {
                    _=tx.closed()=>break,
                    _=tokio::time::sleep(Duration::from_secs(15))=>{}
                }
                if let Ok(next) = self.read() {
                    if next == last {
                        warned = false;
                        continue;
                    }
                    if let Ok(tls) = self.parse(&next) {
                        if tx.send(tls).is_err() {
                            break;
                        }
                        last = next;
                        warned = false;
                        tracing::info!("desktop TLS certificate reloaded");
                        continue;
                    }
                }
                if !warned {
                    tracing::warn!("invalid TLS update, keeping previous certificate");
                    warned = true;
                }
            }
        });
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_ambiguous_names_mismatched_key_and_wrong_host() {
        for name in [
            "1.2.3.4",
            "[::1]",
            "https://test.co",
            "test.co:48443",
            "a.co/..",
            "a..co",
            ".com",
            "*.co",
            "-a.co",
            "a.co.",
        ] {
            assert!(Site::new(name).is_err());
        }
        let site = Site {
            name: "desk.example".into(),
            root: PathBuf::new(),
        };
        let cert = rcgen::generate_simple_self_signed(vec![site.name.clone()]).unwrap();
        let bundle = format!("{}{}", cert.cert.pem(), cert.signing_key.serialize_pem());
        assert!(site.parse(bundle.as_bytes()).is_ok());
        let other = Site {
            name: "else.example".into(),
            root: PathBuf::new(),
        };
        assert!(other.parse(bundle.as_bytes()).is_err());
        let bad = format!(
            "{}{}",
            cert.cert.pem(),
            rcgen::KeyPair::generate().unwrap().serialize_pem()
        );
        assert!(site.parse(bad.as_bytes()).is_err());
    }
}
