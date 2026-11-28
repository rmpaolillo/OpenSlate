//! La busta CAdES-BES «attached» (il file `.p7m`): il documento dentro, con la
//! firma. È quella che in Italia si usa per firmare digitalmente un Word o
//! qualsiasi file che non sia un PDF (RFC 5652 CMS + ETSI EN 319 122).
//!
//! Qui solo la codifica DER: chi firma (Aruba) riceve l'impronta degli
//! attributi firmati, vedi `crate::firmadigitale`.

use anyhow::Result;
use pdfcraft_sign::{Certificate, PublicKey};

const OID_DATA: &[u64] = &[1, 2, 840, 113549, 1, 7, 1];
const OID_SIGNED_DATA: &[u64] = &[1, 2, 840, 113549, 1, 7, 2];
const OID_CONTENT_TYPE: &[u64] = &[1, 2, 840, 113549, 1, 9, 3];
const OID_MESSAGE_DIGEST: &[u64] = &[1, 2, 840, 113549, 1, 9, 4];
const OID_SIGNING_TIME: &[u64] = &[1, 2, 840, 113549, 1, 9, 5];
const OID_SIGNING_CERT_V2: &[u64] = &[1, 2, 840, 113549, 1, 9, 16, 2, 47];
const OID_SHA256: &[u64] = &[2, 16, 840, 1, 101, 3, 4, 2, 1];
const OID_RSA: &[u64] = &[1, 2, 840, 113549, 1, 1, 1];
const OID_ECDSA_SHA256: &[u64] = &[1, 2, 840, 10045, 4, 3, 2];

fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(body);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

/// Un SET OF in DER: gli elementi in ordine di codifica.
fn set_of(mut items: Vec<Vec<u8>>) -> Vec<u8> {
    items.sort();
    tlv(0x31, &items.concat())
}

fn oid(arcs: &[u64]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut put = |mut v: u64| {
        let mut tmp = vec![(v & 0x7f) as u8];
        v >>= 7;
        while v > 0 {
            tmp.push(0x80 | (v & 0x7f) as u8);
            v >>= 7;
        }
        tmp.reverse();
        body.extend(tmp);
    };
    put(arcs[0] * 40 + arcs[1]);
    for &a in &arcs[2..] {
        put(a);
    }
    tlv(0x06, &body)
}

fn int_small(v: u8) -> Vec<u8> {
    tlv(0x02, &[v])
}

/// Un INTEGER dai byte del valore (il numero di serie, già in complemento a due).
fn int_raw(v: &[u8]) -> Vec<u8> {
    tlv(0x02, v)
}

fn octets(v: &[u8]) -> Vec<u8> {
    tlv(0x04, v)
}

fn alg(o: &[u64], null: bool) -> Vec<u8> {
    if null {
        seq(&[&oid(o), &[0x05, 0x00]])
    } else {
        seq(&[&oid(o)])
    }
}

fn attr(o: &[u64], value: Vec<u8>) -> Vec<u8> {
    seq(&[&oid(o), &set_of(vec![value])])
}

fn sha256(b: &[u8]) -> Vec<u8> {
    pdfcraft_sign::DigestAlg::Sha256.digest(&[b])
}

/// Gli attributi firmati come SET (la forma che si firma; nel file vanno con il tag `[0]`).
fn signed_attrs(content: &[u8], cert: &Certificate, now: chrono::DateTime<chrono::Utc>) -> Vec<u8> {
    let time = tlv(0x17, now.format("%y%m%d%H%M%SZ").to_string().as_bytes());
    // ESS signing-certificate-v2: impronta del certificato e chi l'ha emesso
    let issuer_serial = seq(&[&seq(&[&tlv(0xa4, &cert.issuer.raw)]), &int_raw(&cert.serial)]);
    let cert_id = seq(&[&octets(&sha256(&cert.raw)), &issuer_serial]);
    let signing_cert = seq(&[&seq(&[&cert_id])]);
    set_of(vec![
        attr(OID_CONTENT_TYPE, oid(OID_DATA)),
        attr(OID_SIGNING_TIME, time),
        attr(OID_MESSAGE_DIGEST, octets(&sha256(content))),
        attr(OID_SIGNING_CERT_V2, signing_cert),
    ])
}

/// La busta `.p7m` di `content`, firmata da `sign`: riceve gli attributi da
/// firmare (SHA-256) e ridà la firma, già controllata.
pub fn attached(content: &[u8], cert: &Certificate, now: chrono::DateTime<chrono::Utc>, sign: impl FnOnce(&[u8]) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let attrs = signed_attrs(content, cert, now);
    let signature = sign(&attrs)?;
    let sig_alg = match cert.public_key {
        PublicKey::Rsa { .. } => alg(OID_RSA, true),
        PublicKey::P256(_) => alg(OID_ECDSA_SHA256, false),
        _ => anyhow::bail!("il certificato ha una chiave che OpenSlate non sa usare per il .p7m"),
    };
    let mut signed_attrs_implicit = attrs;
    signed_attrs_implicit[0] = 0xa0;
    let sha = alg(OID_SHA256, true);
    let signer_info = seq(&[
        &int_small(1),
        &seq(&[&cert.issuer.raw, &int_raw(&cert.serial)]),
        &sha,
        &signed_attrs_implicit,
        &sig_alg,
        &octets(&signature),
    ]);
    let signed_data = seq(&[
        &int_small(1),
        &set_of(vec![sha.clone()]),
        &seq(&[&oid(OID_DATA), &tlv(0xa0, &octets(content))]),
        &tlv(0xa0, &cert.raw),
        &set_of(vec![signer_info]),
    ]);
    Ok(seq(&[&oid(OID_SIGNED_DATA), &tlv(0xa0, &signed_data)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn der_di_base() {
        assert_eq!(oid(OID_SHA256), [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01]);
        assert_eq!(tlv(0x04, &[0; 200])[..3], [0x04, 0x81, 200]);
        assert_eq!(tlv(0x04, &[0; 300])[..4], [0x04, 0x82, 0x01, 0x2c]);
    }
}
