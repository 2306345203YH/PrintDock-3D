use super::{Client, Info};
use aes::{
    Aes128,
    cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use md5::{Digest, Md5};
use rumqttc::{MqttOptions, TlsConfiguration, Transport};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde::Deserialize;
use serde_json::Value;
use std::{io::Read, net::Ipv4Addr, sync::Arc, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    ip: Ipv4Addr,
    model_id: String,
    device_id: String,
    username: String,
    password: String,
    devicecrt: String,
    devicepk: String,
}

// The LAN session contains the credential for this connection. No slicer keys or
// cloud login are needed. Wire format: stribor/anycubic_kobrax, lan_credentials.py.
fn authorize(http: &Client, info: &Info) -> Result<Session> {
    let url = format!("http://{}:18910/ctrl", info.ip);
    ensure!(
        info.ctrl_info_url == url && info.token.is_ascii() && info.token.len() >= 32,
        "Kobra X 局域网授权信息不完整"
    );
    let ts = chrono::Utc::now().timestamp_millis().to_string();
    let nonce = Uuid::new_v4().simple().to_string();
    let nonce = &nonce[..6];
    let device = Uuid::new_v4().simple().to_string().to_ascii_uppercase();
    let part = format!("{:x}", Md5::digest(&info.token.as_bytes()[..16]));
    let sign = format!("{:x}", Md5::digest(format!("{part}{ts}{nonce}")));
    let response = http
        .post(url)
        .query(&[
            ("ts", ts.as_str()),
            ("nonce", nonce),
            ("sign", &sign),
            ("did", &device),
        ])
        .send()
        .context("Kobra X 未响应局域网授权请求")?;
    ensure!(response.status().is_success(), "Kobra X 拒绝局域网授权");
    let body: Value =
        serde_json::from_reader(response.take(65536)).context("Kobra X 授权响应无效")?;
    ensure!(body["code"] == 200, "Kobra X 未允许局域网连接");
    let iv = body["data"]["token"]
        .as_str()
        .context("缺少 Kobra X 会话令牌")?;
    let bytes = STANDARD.decode(body["data"]["info"].as_str().context("缺少 Kobra X 会话")?)?;
    let cipher =
        cbc::Decryptor::<Aes128>::new_from_slices(&info.token.as_bytes()[16..32], iv.as_bytes())
            .context("Kobra X 会话格式无效")?;
    let data = cipher
        .decrypt_padded_vec_mut::<Pkcs7>(&bytes)
        .context("无法读取 Kobra X 会话")?;
    let session: Session = serde_json::from_slice(&data).context("Kobra X 未提供完整的登录信息")?;
    ensure!(
        session.ip == info.ip
            && session.model_id == info.model_id
            && session.device_id.len() == 32
            && session.device_id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "Kobra X 会话与绑定设备不匹配"
    );
    Ok(session)
}

// The KX uses the same per-device certificate on both sides of mTLS. Its LAN IP
// is not a DNS identity. Pin the exact DER and verify validity and TLS signatures.
#[derive(Debug)]
struct Pin {
    cert: CertificateDer<'static>,
    algorithms: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if end != &self.cert {
            return Err(Error::InvalidCertificate(CertificateError::NotValidForName));
        }
        let (_, cert) = x509_parser::parse_x509_certificate(end)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        if (now.as_secs() as i64) < cert.validity.not_before.timestamp() {
            return Err(Error::InvalidCertificate(CertificateError::NotValidYet));
        }
        if (now.as_secs() as i64) > cert.validity.not_after.timestamp() {
            return Err(Error::InvalidCertificate(CertificateError::Expired));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(msg, cert, sig, &self.algorithms)
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(msg, cert, sig, &self.algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

pub(super) fn mqtt(http: &Client, info: &Info) -> Result<(MqttOptions, String)> {
    let session = authorize(http, info)?;
    let cert = rustls_pemfile::certs(&mut session.devicecrt.as_bytes())
        .next()
        .context("缺少 Kobra X 证书")??;
    let key = rustls_pemfile::private_key(&mut session.devicepk.as_bytes())?
        .context("缺少 Kobra X 会话密钥")?;
    #[allow(
        deprecated,
        reason = "The selected rustls provider is ring for Windows MSVC builds"
    )]
    let provider = ring::default_provider();
    let pin = Pin {
        cert: cert.clone(),
        algorithms: provider.signature_verification_algorithms,
    };
    let tls = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(pin))
        .with_client_auth_cert(vec![cert], key)
        .context("Kobra X 会话证书无效")?;
    let mut options = MqttOptions::new(
        format!("printdock-{}", Uuid::new_v4().simple()),
        info.ip.to_string(),
        9883,
    );
    options
        .set_credentials(session.username, session.password)
        .set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(
            Arc::new(tls),
        )))
        .set_keep_alive(Duration::from_secs(15))
        .set_max_packet_size(1024 * 1024, 8192);
    Ok((
        options,
        format!("{}/{}", session.model_id, session.device_id),
    ))
}
