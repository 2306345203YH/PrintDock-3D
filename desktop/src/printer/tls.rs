use anyhow::{Context, Result, ensure};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_cert_signed_by_trust_anchor,
    },
    crypto::{
        WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature,
        verify_tls13_signature_with_raw_key,
    },
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime},
    server::ParsedCertificate,
};
use std::{
    collections::BTreeSet,
    net::{Ipv4Addr, TcpStream},
    sync::Arc,
    time::Duration,
};
use x509_parser::{
    oid_registry::OID_PKCS1_SHA256WITHRSA,
    prelude::{X509Certificate, X509Version},
};

const PRINTER_CA: &[u8] = include_bytes!("../../../app/bambu_ca.pem");

// Bambu identifies the device by serial in the certificate CN, not by its changing LAN IP.
#[derive(Debug)]
struct PrinterVerifier {
    serials: BTreeSet<String>,
    roots: RootCertStore,
    algorithms: WebPkiSupportedAlgorithms,
    camera_chain: Vec<CertificateDer<'static>>,
}

fn parse(der: &[u8]) -> Result<X509Certificate<'_>, Error> {
    let (rest, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
    if !rest.is_empty() {
        return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
    }
    Ok(cert)
}

fn certificate_serial(der: &[u8]) -> Result<String, Error> {
    let cert = parse(der)?;
    let mut names = cert.subject().iter_common_name();
    let serial = names
        .next()
        .and_then(|cn| cn.as_str().ok())
        .ok_or(Error::InvalidCertificate(CertificateError::BadEncoding))?;
    if serial.is_empty() || names.next().is_some() {
        return Err(Error::InvalidCertificate(CertificateError::NotValidForName));
    }
    Ok(serial.to_owned())
}

// Older A1 firmware presents a v1 leaf, which webpki's v3 chain parser cannot
// represent. Accept only a direct RSA/SHA-256 signature by the bundled BBL CA.
fn verify_v1(leaf: &X509Certificate<'_>, now: UnixTime) -> Result<(), Error> {
    let invalid = Error::InvalidCertificate(CertificateError::BadEncoding);
    if leaf.version() != X509Version::V1
        || !leaf.extensions().is_empty()
        || leaf.issuer_uid.is_some()
        || leaf.subject_uid.is_some()
        || leaf.signature_algorithm != leaf.tbs_certificate.signature
        || leaf.signature_algorithm.algorithm != OID_PKCS1_SHA256WITHRSA
        || leaf.signature_value.unused_bits != 0
    {
        return Err(invalid);
    }
    let time = now.as_secs() as i64;
    if time < leaf.validity.not_before.timestamp() {
        return Err(Error::InvalidCertificate(CertificateError::NotValidYet));
    }
    if time > leaf.validity.not_after.timestamp() {
        return Err(Error::InvalidCertificate(CertificateError::Expired));
    }
    let mut pem = PRINTER_CA;
    for root in rustls_pemfile::certs(&mut pem) {
        let der = root.map_err(|_| invalid.clone())?;
        let ca = parse(&der)?;
        if ca.subject() != leaf.issuer() || !ca.is_ca() {
            continue;
        }
        let spki = SubjectPublicKeyInfoDer::from(ca.public_key().raw);
        let key = webpki::RawPublicKeyEntity::try_from(&spki).map_err(|_| invalid.clone())?;
        if key
            .verify_signature(
                webpki::ring::RSA_PKCS1_2048_8192_SHA256,
                leaf.tbs_certificate.as_ref(),
                &leaf.signature_value.data,
            )
            .is_ok()
        {
            return Ok(());
        }
    }
    Err(Error::InvalidCertificate(CertificateError::UnknownIssuer))
}

impl ServerCertVerifier for PrinterVerifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // Some LAN video servers send only the leaf. Accept intermediates
        // from this printer's verified MQTT endpoint for this exact leaf.
        let intermediates = match self.camera_chain.split_first() {
            Some((same, chain)) if same == leaf => chain,
            Some(_) => return Err(Error::InvalidCertificate(CertificateError::NotValidForName)),
            None => intermediates,
        };
        let cert = parse(leaf)?;
        if cert.version() == X509Version::V1 {
            verify_v1(&cert, now)?;
        } else {
            verify_server_cert_signed_by_trust_anchor(
                &ParsedCertificate::try_from(leaf)?,
                &self.roots,
                intermediates,
                now,
                self.algorithms.all,
            )?;
        }
        if !self.serials.contains(&certificate_serial(leaf.as_ref())?) {
            return Err(Error::InvalidCertificate(CertificateError::NotValidForName));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let leaf = parse(cert)?;
        if leaf.version() != X509Version::V1 {
            return verify_tls12_signature(message, cert, sig, &self.algorithms);
        }
        let spki = SubjectPublicKeyInfoDer::from(leaf.public_key().raw);
        let key = webpki::RawPublicKeyEntity::try_from(&spki)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        let valid = self.algorithms.mapping.iter().any(|(scheme, algorithms)| {
            *scheme == sig.scheme
                && algorithms
                    .iter()
                    .any(|alg| key.verify_signature(*alg, message, sig.signature()).is_ok())
        });
        if !valid {
            return Err(Error::InvalidCertificate(CertificateError::BadSignature));
        }
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let leaf = parse(cert)?;
        if leaf.version() == X509Version::V1 {
            return verify_tls13_signature_with_raw_key(
                message,
                &SubjectPublicKeyInfoDer::from(leaf.public_key().raw),
                sig,
                &self.algorithms,
            );
        }
        verify_tls13_signature(message, cert, sig, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

pub(super) fn config(local_serial: Option<&str>) -> Result<Arc<ClientConfig>> {
    make_config(local_serial.map(|s| BTreeSet::from([s.to_owned()])), vec![])
}

pub(super) fn camera_config(
    serial: &str,
    chain: &[CertificateDer<'_>],
) -> Result<Arc<ClientConfig>> {
    ensure!(!chain.is_empty(), "缺少摄像头的设备证书");
    make_config(
        Some(BTreeSet::from([serial.to_owned()])),
        chain
            .iter()
            .cloned()
            .map(CertificateDer::into_owned)
            .collect(),
    )
}

// A running Studio process knows the address. Verify the printer's own TLS
// identity against saved devices before retrieving a matching access code.
pub(crate) fn studio_identity(ip: Ipv4Addr, saved: &BTreeSet<&str>) -> Result<String> {
    ensure!(
        ip.is_private() && !saved.is_empty(),
        "没有可匹配的 Studio 设备"
    );
    let cfg = make_config(
        Some(saved.iter().map(|s| (*s).to_string()).collect()),
        vec![],
    )?;
    let timeout = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&(ip, 8883).into(), timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut conn = rustls::ClientConnection::new(cfg, ServerName::IpAddress(ip.into()))?;
    conn.complete_io(&mut stream)?;
    let cert = conn
        .peer_certificates()
        .and_then(|chain| chain.first())
        .context("缺少打印机证书")?;
    Ok(certificate_serial(cert.as_ref())?)
}

fn make_config(
    local_serials: Option<BTreeSet<String>>,
    camera_chain: Vec<CertificateDer<'static>>,
) -> Result<Arc<ClientConfig>> {
    #[allow(
        deprecated,
        reason = "The selected rustls provider is ring for Windows MSVC builds"
    )]
    let provider = ring::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let builder = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?;
    let config = if let Some(serials) = local_serials {
        let mut roots = RootCertStore::empty();
        let mut pem = PRINTER_CA;
        for cert in rustls_pemfile::certs(&mut pem) {
            roots.add(cert?)?;
        }
        let verifier = PrinterVerifier {
            serials,
            roots,
            algorithms,
            camera_chain,
        };
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth()
    } else {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_identity_requires_matching_cn_in_addition_to_chain() {
        let mut pem = PRINTER_CA;
        let cert = rustls_pemfile::certs(&mut pem).next().unwrap().unwrap();
        assert_eq!(certificate_serial(&cert).unwrap(), "BBL CA2 RSA");
        assert!(certificate_serial(b"invalid").is_err());
        assert!(studio_identity(Ipv4Addr::LOCALHOST, &BTreeSet::from(["01PTEST"])).is_err());
        assert!(config(Some("01PTEST")).is_ok());
        assert!(config(None).is_ok());
    }

    #[test]
    fn legacy_verifier_never_accepts_a_v3_ca_or_extra_data() {
        let mut pem = PRINTER_CA;
        for der in rustls_pemfile::certs(&mut pem) {
            let der = der.unwrap();
            let root = parse(&der).unwrap();
            assert!(verify_v1(&root, UnixTime::now()).is_err());
            let mut extra = der.as_ref().to_vec();
            extra.push(0);
            assert!(parse(&extra).is_err());
        }
    }
}
