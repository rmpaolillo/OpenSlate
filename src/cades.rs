//! La busta CAdES-BES «attached» (il file `.p7m`): il documento dentro, con la
//! firma. È quella che in Italia si usa per firmare digitalmente un Word o
//! qualsiasi file che non sia un PDF (RFC 5652 CMS + ETSI EN 319 122).
//!
//! Qui solo la codifica DER: chi firma (Aruba) riceve l'impronta degli
//! attributi firmati, vedi `crate::firmadigitale`.

use anyhow::{anyhow, bail, Result};
use pdfcraft_sign::{Certificate, PublicKey};
use std::path::Path;

const OID_DATA: &[u64] = &[1, 2, 840, 113549, 1, 7, 1];
const OID_SIGNED_DATA: &[u64] = &[1, 2, 840, 113549, 1, 7, 2];
const OID_CONTENT_TYPE: &[u64] = &[1, 2, 840, 113549, 1, 9, 3];
const OID_MESSAGE_DIGEST: &[u64] = &[1, 2, 840, 113549, 1, 9, 4];
const OID_SIGNING_TIME: &[u64] = &[1, 2, 840, 113549, 1, 9, 5];
const OID_SIGNING_CERT_V2: &[u64] = &[1, 2, 840, 113549, 1, 9, 16, 2, 47];
const OID_SHA256: &[u64] = &[2, 16, 840, 1, 101, 3, 4, 2, 1];
const OID_RSA_SHA256: &[u64] = &[1, 2, 840, 113549, 1, 1, 11];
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
        PublicKey::Rsa { .. } => alg(OID_RSA_SHA256, true),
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

/// Un file `.p7m` aperto: il documento dentro e chi l'ha firmato.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    /// Il documento com'era prima della firma: i byte esatti dentro la busta.
    pub content: Vec<u8>,
    pub signer: String,
    /// Chi ha emesso il certificato (la CA).
    pub issuer: String,
    /// Quando si è firmato (ora locale), se la busta lo dice.
    pub when: Option<String>,
    /// Dal quando al quando il certificato era valido.
    pub certificate_validity: String,
    /// La firma corrisponde al contenuto: nessuno l'ha toccato dopo la firma.
    pub intact: bool,
    /// Il certificato era valido alla data della firma (`None`: la busta non dice quando).
    pub valid_at_signing: Option<bool>,
    /// Irregolarità tollerate nella codifica (BER…).
    pub notes: Vec<String>,
}

/// Un `.p7m` (busta CAdES con dentro il documento).
pub fn is_p7m(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("p7m"))
}

fn when(t: pdfcraft_sign::Time) -> String {
    chrono::DateTime::from_timestamp(t.unix(), 0).map(|d| d.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M:%S").to_string()).unwrap_or_default()
}

/// Apre un `.p7m`: il documento dentro, chi l'ha firmato, quando, e se la firma
/// è integra (il contenuto corrisponde alla firma) e il certificato era valido
/// in quel momento. La catena di certificati non si verifica qui.
pub fn open(bytes: &[u8]) -> Result<Opened> {
    use pdfcraft_sign::cms::{DATA, SignedData};
    let sd = SignedData::parse(bytes).map_err(|e| anyhow!("busta .p7m illeggibile: {e}"))?;
    let content = sd.content.clone().ok_or_else(|| anyhow!("la busta non contiene il documento (una firma «detached», .p7s): serve il file originale insieme"))?;
    if sd.econtent_type != DATA {
        bail!("la busta non contiene un documento (tipo {})", sd.econtent_type);
    }
    let cert = sd.signer_certificate().ok_or_else(|| anyhow!("il certificato di chi ha firmato non è nella busta"))?;
    let mut notes: Vec<String> = sd.quirks.iter().map(|q| q.to_string()).collect();
    // la firma copre gli attributi firmati, fra i quali l'impronta del documento: si
    // controllano tutte e due (la seconda anche da sola non basta: si possono cambiare i
    // byte e lasciare la firma com'è)
    let digest = sd.signer.digest.digest(&[&content]);
    let mut intact = match sd.verify_signature(cert, &digest) {
        Ok(b) => b,
        Err(e) => {
            notes.push(format!("firma non verificabile: {e}"));
            false
        }
    };
    if sd.signer.signed_attrs.is_some() && sd.signer.message_digest.as_deref() != Some(digest.as_slice()) {
        intact = false;
    }
    let valid_at_signing = sd.signer.signing_time.map(|t| cert.valid_at(t));
    Ok(Opened {
        content,
        signer: cert.display_name(),
        issuer: cert.issuer.display_name(),
        when: sd.signer.signing_time.map(when),
        certificate_validity: format!("{} – {}", when(cert.not_before), when(cert.not_after)),
        intact,
        valid_at_signing,
        notes,
    })
}

/// L'estensione del documento dentro una busta, dai suoi primi byte (la busta
/// non dice che formato ha).
pub fn inner_ext(b: &[u8]) -> &'static str {
    if b.starts_with(b"%PDF") {
        return "pdf";
    }
    if b.starts_with(b"PK\x03\x04") {
        const WORD: &[u8] = b"word/document.xml";
        const ODT: &[u8] = b"application/vnd.oasis.opendocument.text";
        if b.windows(WORD.len()).any(|w| w == WORD) {
            return "docx";
        }
        if b.windows(ODT.len()).any(|w| w == ODT) {
            return "odt";
        }
        return "zip";
    }
    if b.starts_with(b"\x89PNG") {
        return "png";
    }
    if b.starts_with(b"\xff\xd8\xff") {
        return "jpg";
    }
    if b.starts_with(b"RIFF") && b.get(8..12).is_some_and(|w| w == b"WEBP") {
        return "webp";
    }
    if b.starts_with(b"GIF8") {
        return "gif";
    }
    if b.starts_with(b"BM") {
        return "bmp";
    }
    if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        return "tif";
    }
    if b.starts_with(b"{\\rtf") {
        return "rtf";
    }
    if b.starts_with(b"<") {
        return if b.windows(4).any(|w| w.eq_ignore_ascii_case(b"<svg")) { "svg" } else { "html" };
    }
    if std::str::from_utf8(b).is_ok() && !b.contains(&0) {
        return "txt";
    }
    "bin"
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_sign::PrivateKey;

    #[test]
    fn der_di_base() {
        assert_eq!(oid(OID_SHA256), [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01]);
        assert_eq!(tlv(0x04, &[0; 200])[..3], [0x04, 0x81, 200]);
        assert_eq!(tlv(0x04, &[0; 300])[..4], [0x04, 0x82, 0x01, 0x2c]);
    }

    fn busta(content: &[u8]) -> (Certificate, Vec<u8>) {
        let key = PrivateKey::generate_rsa(2048).unwrap();
        let name = pdfcraft_sign::Name::build("Mario Rossi", "", "", "", "IT");
        let from = pdfcraft_sign::Time { year: 2026, month: 1, day: 1, hour: 0, minute: 0, second: 0 };
        let cert = Certificate::self_signed(&name, &key, from, 3, &[7]).unwrap();
        let now = chrono::Utc::now();
        let p7m = attached(content, &cert, now, |attrs| Ok(key.sign(pdfcraft_sign::DigestAlg::Sha256, attrs)?)).unwrap();
        (cert, p7m)
    }

    #[test]
    fn un_p7m_si_riapre() {
        let doc = b"%PDF-1.7 un documento firmato";
        let (cert, p7m) = busta(doc);
        assert!(is_p7m(Path::new("x.docx.P7M")) && !is_p7m(Path::new("x.pdf")));
        let o = open(&p7m).unwrap();
        assert_eq!(o.content, doc);
        assert_eq!(o.signer, cert.display_name());
        assert!(o.intact, "{o:?}");
        assert_eq!(o.valid_at_signing, Some(true));
        let today = chrono::Local::now().format("%d/%m/%Y").to_string();
        assert!(o.when.as_deref().is_some_and(|w| w.starts_with(&today)), "{:?}", o.when);
        assert!(o.certificate_validity.starts_with("01/01/2026"), "{}", o.certificate_validity);
        assert!(o.notes.is_empty(), "{:?}", o.notes);
        // cambiato dopo la firma: la firma non corrisponde più
        let i = p7m.windows(doc.len()).position(|w| w == doc).unwrap();
        let mut rotto = p7m.clone();
        rotto[i + 8] = b'X';
        assert!(!open(&rotto).unwrap().intact);
        // non è una busta
        assert!(open(b"PK\x03\x04 zip").unwrap_err().to_string().contains("illeggibile"));
    }

    /// Prova a mano: `P7M=/percorso/file.p7m cargo test p7m_vero -- --nocapture`
    /// apre un file firmato altrove (Aruba, Dike…) e stampa chi ha firmato.
    #[test]
    #[ignore]
    fn p7m_vero() {
        let Ok(p) = std::env::var("P7M") else { return };
        let o = open(&std::fs::read(p).unwrap()).unwrap();
        eprintln!("{}\n{} · {}\nintact={} valid={:?}\n{}", o.signer, o.issuer, o.when.as_deref().unwrap_or("-"), o.intact, o.valid_at_signing, o.certificate_validity);
        assert!(o.intact);
    }

    #[test]
    fn formato_del_documento_dentro() {
        assert_eq!(inner_ext(b"%PDF-1.7\n"), "pdf");
        assert_eq!(inner_ext(b"PK\x03\x04xxword/document.xml"), "docx");
        assert_eq!(inner_ext(b"PK\x03\x04mimetypeapplication/vnd.oasis.opendocument.text"), "odt");
        assert_eq!(inner_ext(b"PK\x03\x04 altro"), "zip");
        assert_eq!(inner_ext(b"\x89PNG\r\n"), "png");
        assert_eq!(inner_ext(b"\xff\xd8\xff\xe0"), "jpg");
        assert_eq!(inner_ext(b"RIFF\0\0\0\0WEBPVP8 "), "webp");
        assert_eq!(inner_ext(b"<?xml version=\"1.0\"?><svg xmlns=\"\">"), "svg");
        assert_eq!(inner_ext(b"<!DOCTYPE html><html>"), "html");
        assert_eq!(inner_ext(b"# Titolo\n\ntesto"), "txt");
        assert_eq!(inner_ext(b"\0\x01\x02"), "bin");
    }
}
