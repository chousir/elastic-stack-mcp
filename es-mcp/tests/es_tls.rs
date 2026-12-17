//! Certificate handling against a real TLS server: `ES_CA_CERT` set means the
//! Elasticsearch certificate is verified, unset means any certificate is accepted.

use std::{sync::Arc, time::Duration};

use es_mcp::{
    config::{EsAuth, EsConfig, Limits},
    es_client::EsClient,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

const CA: &str = "\
-----BEGIN CERTIFICATE-----
MIIBijCCAS+gAwIBAgIUAn014l86LtWLa1lyHKd085UolW0wCgYIKoZIzj0EAwIw
GTEXMBUGA1UEAwwOZXMtbWNwIHRlc3QgQ0EwIBcNMjYxMjE2MDU1MTA0WhgPMjEy
NjExMjIwNTUxMDRaMBkxFzAVBgNVBAMMDmVzLW1jcCB0ZXN0IENBMFkwEwYHKoZI
zj0CAQYIKoZIzj0DAQcDQgAE2BDaH+LsShWwpGbxkbBHa9E3AonyWbQof6uu2rLm
wkSskh9i/C2YdajfpNmhEc6eNmc7mI1QXe9l6qgVCsXVdKNTMFEwHQYDVR0OBBYE
FAoK6WrhnwPjA6K97VHzU/uqo7Q+MB8GA1UdIwQYMBaAFAoK6WrhnwPjA6K97VHz
U/uqo7Q+MA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSQAwRgIhAPwsM1mu
a5rtNHYEGxO8WIMmkVa3F9+fpxJHGr5HtGpkAiEAzL5Oq2Ii13cF38bvEL+Tj2Ni
M3T1zxSqh57Ftt1d0Mg=
-----END CERTIFICATE-----
";
const UNRELATED_CA: &str = "\
-----BEGIN CERTIFICATE-----
MIIBhjCCASugAwIBAgIUcdyMBRe+sA3Jv0FjNwC4QLvqXlUwCgYIKoZIzj0EAwIw
FzEVMBMGA1UEAwwMdW5yZWxhdGVkIENBMCAXDTI2MTIxNjA1NTEwNFoYDzIxMjYx
MTIyMDU1MTA0WjAXMRUwEwYDVQQDDAx1bnJlbGF0ZWQgQ0EwWTATBgcqhkjOPQIB
BggqhkjOPQMBBwNCAATSah/l47S5hOgVrBkYL4P0fTUBpNjGYjk4QiFfXZ55FNmt
dGIXzSZr2uOe6zAE93bW8XhR+Hay5Iwtpuj4DN9Bo1MwUTAdBgNVHQ4EFgQU1ini
6pDrTkZgDHCKTUp4ptVo8h0wHwYDVR0jBBgwFoAU1ini6pDrTkZgDHCKTUp4ptVo
8h0wDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNJADBGAiEAyyT74hi6X0TV
YqdPXjWSVW0UVrJNtegFuSHb9XH84owCIQCWu4aXzWIHO6qVoKeJfrvRo5DeJ5Ex
vR4be14xl/JLKw==
-----END CERTIFICATE-----
";
/// Issued by `CA` for `localhost`; key used nowhere else.
const SERVER_CERT: &str = "\
-----BEGIN CERTIFICATE-----
MIIBqTCCAU+gAwIBAgIUSHJ34MQyz6CKMC5F0WHBnNX0TFcwCgYIKoZIzj0EAwIw
GTEXMBUGA1UEAwwOZXMtbWNwIHRlc3QgQ0EwIBcNMjYxMjE2MDU1MTA0WhgPMjEy
NjExMjIwNTUxMDRaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEG
CCqGSM49AwEHA0IABBIs4fLzkEiZtrQDUcGpcW46HT73TDzfaz4VJWFB6iZ+V2bP
xMqwrwYh/h5H9PNOFWluqdo4I+1E0MAGIAVUcR6jeDB2MBQGA1UdEQQNMAuCCWxv
Y2FsaG9zdDAJBgNVHRMEAjAAMBMGA1UdJQQMMAoGCCsGAQUFBwMBMB0GA1UdDgQW
BBRki3vNaEm8P0WhKu1bMMPZWvUpeTAfBgNVHSMEGDAWgBQKCulq4Z8D4wOive1R
81P7qqO0PjAKBggqhkjOPQQDAgNIADBFAiEAtKlzLr2FMJchsbi3xkcm6Egcnri/
GzagIq2gVUCnKOcCIHN2UJuW+Be9bshD+z/bzp1urFMQuJxuc+6Br9Lzpqnp
-----END CERTIFICATE-----
";
const SERVER_KEY: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgGwKEDrd9pv+Akeic
WFymQMUmGHmQx9Bp7QmgUGILeXShRANCAAQSLOHy85BImba0A1HBqXFuOh0+90w8
32s+FSVhQeomfldmz8TKsK8GIf4eR/TzThVpbqnaOCPtRNDABiAFVHEe
-----END PRIVATE KEY-----
";

/// Answers every request with an empty `_field_caps` body.
async fn start_es() -> u16 {
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(SERVER_CERT.as_bytes()).unwrap()],
            PrivateKeyDer::from_pem_slice(SERVER_KEY.as_bytes()).unwrap(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let _ = tls.read(&mut [0; 4096]).await;
                let body = r#"{"indices":[],"fields":{}}"#;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tls.write_all(reply.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    port
}

fn client(host: &str, port: u16, ca: Option<&str>) -> anyhow::Result<EsClient> {
    EsClient::new(
        &EsConfig {
            url: format!("https://{host}:{port}"),
            auth: EsAuth::ApiKey("dGVzdDprZXk=".into()),
            ca_cert_pem: ca.map(|pem| pem.as_bytes().to_vec()),
            request_timeout: Duration::from_secs(5),
        },
        &Limits::default(),
    )
}

async fn connects(host: &str, port: u16, ca: Option<&str>) -> bool {
    client(host, port, ca)
        .unwrap()
        .field_caps("alert-rollover-*", "*", None)
        .await
        .is_ok()
}

#[tokio::test]
async fn with_ca_the_certificate_is_verified() {
    let port = start_es().await;
    assert!(connects("localhost", port, Some(CA)).await);
    assert!(!connects("localhost", port, Some(UNRELATED_CA)).await);
    assert!(
        !connects("127.0.0.1", port, Some(CA)).await,
        "the certificate is only valid for localhost"
    );
}

#[tokio::test]
async fn without_ca_any_certificate_is_accepted() {
    let port = start_es().await;
    assert!(connects("localhost", port, None).await);
    assert!(connects("127.0.0.1", port, None).await);
}

#[test]
fn ca_file_without_certificate_is_an_error() {
    assert!(client("localhost", 1, Some("not a certificate")).is_err());
}
