//! Firma digitale PAdES con la firma remota di Aruba (OTP), sul computer e
//! sul telefono.
//!
//! - Il PDF, la `/ByteRange` e la busta CMS li scrive PdfCraft (`pdfcraft-sign`),
//!   come per ogni altra firma digitale: il file non lascia il computer.
//! - Ad Aruba va solo l'impronta (SHA-256) degli attributi firmati, con
//!   l'operazione `signhash` del suo servizio ARSS (SOAP); torna la firma RSA,
//!   che si controlla col certificato dell'utente prima di metterla nel PDF.
//! - Il certificato (e il suo identificativo) si legge con `listCert`, che
//!   chiede solo la password: niente OTP sprecati per controllare l'account.
//!
//! Password e codici OTP non si salvano e non finiscono nei messaggi d'errore.
//! Quando la firma remota entrerà in PdfCraft (storytold/pdfcraft#4045), questo
//! modulo potrà lasciare il posto alla sua.

use anyhow::{anyhow, bail, Context, Result};
use pdfcraft_sign::{Certificate, DigestAlg, DigitalId, PrivateKey};
use std::sync::{Arc, Mutex};

/// Il servizio di firma remota di Aruba.
const ENDPOINT: &str = "https://arss.arubapec.it/ArubaSignService/ArubaSignService";
const NS: &str = "http://arubasignservice.arubapec.it/";
/// Il tipo di dispositivo delle firme remote di Aruba.
const HSM: &str = "COSIGN";

/// L'account di firma remota: `utente@dominio` come nel SelfCare di Aruba
/// (per una firma comprata su pec.it il dominio è `firma`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Account {
    pub user: String,
    pub domain: String,
}

impl Account {
    /// Da `utente@dominio` (o solo `utente`: dominio `firma`).
    pub fn parse(s: &str) -> Account {
        let s = s.trim();
        match s.rsplit_once('@') {
            Some((u, d)) if !u.is_empty() && !d.is_empty() => Account { user: u.trim().into(), domain: d.trim().into() },
            _ => Account { user: s.into(), domain: "firma".into() },
        }
    }

    pub fn label(&self) -> String {
        format!("{}@{}", self.user, self.domain)
    }
}

/// Un certificato di firma dell'account.
#[derive(Clone, Debug)]
pub struct RemoteCert {
    /// L'identificativo per `signhash` (`NEW_2025:…-AS0`).
    pub id: String,
    /// Il certificato (DER).
    pub der: Vec<u8>,
    /// Il titolare (dal certificato).
    pub holder: String,
}

/// Chi porta le richieste ad Aruba: HTTPS nel programma, finto nelle prove.
pub trait Transport: Send + Sync {
    /// Manda l'envelope SOAP e ritorna la risposta (anche quella di un errore SOAP).
    fn post(&self, body: &str) -> Result<String>;
}

/// HTTPS verso Aruba (ureq, come la chat AI).
pub struct Https;

impl Transport for Https {
    fn post(&self, body: &str) -> Result<String> {
        let r = ureq::post(ENDPOINT)
            .timeout(std::time::Duration::from_secs(90))
            .set("Content-Type", "text/xml; charset=utf-8")
            .set("SOAPAction", "\"\"")
            .send_string(body);
        match r {
            Ok(resp) => Ok(resp.into_string()?),
            // un SOAP Fault arriva con HTTP 500: la risposta dice perché
            Err(ureq::Error::Status(_, resp)) => Ok(resp.into_string()?),
            Err(e) => Err(anyhow!("Aruba non risponde ({e}): controlla la connessione")),
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn element(name: &str, value: &str) -> String {
    format!("<{name}>{}</{name}>", escape(value))
}

fn envelope(op: &str, children: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><soapenv:Envelope xmlns:soapenv=\"http://schemas.xmlsoap.org/soap/envelope/\" xmlns:arss=\"{NS}\"><soapenv:Body><arss:{op}>{children}</arss:{op}></soapenv:Body></soapenv:Envelope>"
    )
}

/// Le credenziali (`auth` dello schema, i campi in ordine): `tag` è
/// `Identity` per `listCert`, `identity` per `signhash`.
fn identity(tag: &str, acc: &Account, password: &str, otp: Option<&str>) -> String {
    let mut s = String::new();
    if let Some(otp) = otp {
        s.push_str(&element("otpPwd", otp));
    }
    s.push_str(&element("typeHSM", HSM));
    s.push_str(&element("typeOtpAuth", &acc.domain));
    s.push_str(&element("user", &acc.user));
    s.push_str(&element("userPWD", password));
    format!("<{tag}>{s}</{tag}>")
}

/// Toglie i segreti da un testo (un messaggio di Aruba potrebbe ripeterli).
fn redact(s: &str, secrets: &[&str]) -> String {
    let mut s = s.to_string();
    for x in secrets.iter().filter(|x| x.len() >= 3) {
        s = s.replace(*x, "•••");
    }
    s
}

/// Il figlio `name` (senza prefisso) di `node`.
fn child<'a>(node: roxmltree::Node<'a, 'a>, name: &str) -> Option<&'a str> {
    node.children().find(|c| c.tag_name().name() == name).and_then(|c| c.text())
}

/// Il messaggio per l'utente da `status`/`return_code`/`description` di Aruba.
fn refusal(ret: roxmltree::Node, what: &str, secrets: &[&str]) -> anyhow::Error {
    let desc = redact(child(ret, "description").unwrap_or("").trim(), secrets);
    // a volte il codice è solo nella descrizione: «Error 0003 - Invalid User Credentials»
    let code = match child(ret, "return_code").map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) => c.to_string(),
        None => desc.strip_prefix("Error ").and_then(|r| r.get(..4)).filter(|c| c.bytes().all(|b| b.is_ascii_digit())).unwrap_or("").to_string(),
    };
    let why = match code.as_str() {
        "0004" => "codice OTP sbagliato, già usato o scaduto (o OTP bloccato: in quel caso sbloccalo dal SelfCare di Aruba)".to_string(),
        "0003" => "utente, dominio o password della firma remota sbagliati: controlla maiuscole e minuscole nella password. L'utente della firma remota è nella Welcome Letter di Aruba".to_string(),
        "0001" => format!("Aruba dice che la richiesta non è valida: {desc}"),
        _ if desc.is_empty() => format!("errore {code}"),
        "" => desc,
        _ => format!("{desc} (errore {code})"),
    };
    anyhow!("{what}: {why}")
}

/// Chiama `op` e ritorna il testo della risposta, già controllato (non un SOAP Fault).
fn call(t: &dyn Transport, op: &str, children: &str, secrets: &[&str]) -> Result<String> {
    let text = t.post(&envelope(op, children))?;
    let doc = roxmltree::Document::parse(&text).map_err(|_| anyhow!("Aruba ha risposto in un modo che non capisco"))?;
    if let Some(f) = doc.descendants().find(|n| n.tag_name().name() == "Fault") {
        let msg = f.descendants().find(|n| n.tag_name().name() == "faultstring").and_then(|n| n.text()).unwrap_or("errore");
        bail!("Aruba: {}", redact(msg, secrets));
    }
    Ok(text)
}

/// L'elemento `return` della risposta.
fn returned<'a>(doc: &'a roxmltree::Document<'a>) -> Result<roxmltree::Node<'a, 'a>> {
    doc.descendants().find(|n| n.tag_name().name() == "return").ok_or_else(|| anyhow!("Aruba ha risposto senza risultato"))
}

fn b64(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(clean).ok()
}

/// I certificati di firma dell'account (solo password: nessun OTP).
pub fn certificates(t: &dyn Transport, acc: &Account, password: &str) -> Result<Vec<RemoteCert>> {
    let secrets = [password];
    let text = call(t, "listCert", &identity("Identity", acc, password, None), &secrets)?;
    let doc = roxmltree::Document::parse(&text)?;
    let ret = returned(&doc)?;
    if !child(ret, "status").unwrap_or("").trim().eq_ignore_ascii_case("OK") {
        return Err(refusal(ret, "Aruba non ha dato i certificati", &secrets));
    }
    let mut out = Vec::new();
    // prima `app1` (i certificati di firma), poi `app2`
    for list in ["app1", "app2"] {
        for c in ret.children().filter(|c| c.tag_name().name() == list) {
            let (Some(id), Some(der)) = (child(c, "id"), child(c, "value").and_then(b64)) else { continue };
            let Ok(cert) = Certificate::parse(&der) else { continue };
            let holder = cert.subject.common_name().map(String::from).unwrap_or_else(|| cert.subject.display_name());
            out.push(RemoteCert { id: id.trim().to_string(), der, holder });
        }
    }
    if out.is_empty() {
        bail!("nell'account {} non c'è un certificato di firma", acc.label());
    }
    Ok(out)
}

/// Chi firma l'impronta: Aruba, o uno finto nelle prove. `msg` è quello che
/// PdfCraft fa firmare (gli attributi firmati): ad Aruba va solo `digest`.
trait HashSigner: Send + Sync {
    fn sign(&self, alg: DigestAlg, msg: &[u8], digest: &[u8]) -> Result<Vec<u8>>;
}

/// `signhash` di Aruba, con l'OTP (buono per una firma sola).
struct Arss {
    t: Arc<dyn Transport>,
    acc: Account,
    password: String,
    otp: String,
    cert_id: String,
}

impl HashSigner for Arss {
    fn sign(&self, alg: DigestAlg, _msg: &[u8], digest: &[u8]) -> Result<Vec<u8>> {
        use base64::Engine;
        let hashtype = match alg {
            DigestAlg::Sha256 => "SHA256",
            DigestAlg::Sha384 => "SHA384",
            DigestAlg::Sha512 => "SHA512",
            other => bail!("impronta {} non usata da Aruba", other.name()),
        };
        let secrets = [self.password.as_str(), self.otp.as_str()];
        let req = [
            element("certID", &self.cert_id),
            element("hash", &base64::engine::general_purpose::STANDARD.encode(digest)),
            element("hashtype", hashtype),
            identity("identity", &self.acc, &self.password, Some(&self.otp)),
            element("requirecert", "false"),
        ]
        .concat();
        let text = call(&*self.t, "signhash", &format!("<SignHashRequest>{req}</SignHashRequest>"), &secrets)?;
        let doc = roxmltree::Document::parse(&text)?;
        let ret = returned(&doc)?;
        let status = child(ret, "status").unwrap_or("").trim();
        match child(ret, "signature").filter(|s| !s.trim().is_empty()) {
            Some(sig) if !status.eq_ignore_ascii_case("KO") => b64(sig).ok_or_else(|| anyhow!("Aruba ha dato una firma illeggibile")),
            _ => Err(refusal(ret, "Aruba non ha firmato", &secrets)),
        }
    }
}

/// La chiave per PdfCraft: chiede la firma a `signer` e la controlla col
/// certificato prima di darla (una firma sbagliata non entra mai nel PDF).
struct RemoteKey {
    signer: Box<dyn HashSigner>,
    public: pdfcraft_sign::PublicKey,
    /// L'errore vero (PdfCraft riceve solo «firma remota non riuscita»).
    error: Arc<Mutex<Option<anyhow::Error>>>,
}

impl RemoteKey {
    fn checked(&self, alg: DigestAlg, msg: &[u8]) -> Result<Vec<u8>> {
        use pdfcraft_sign::keys::Scheme;
        use pdfcraft_sign::PublicKey;
        let digest = alg.digest(&[msg]);
        let sig = self.signer.sign(alg, msg, &digest)?;
        let scheme = match &self.public {
            PublicKey::Rsa { .. } => Scheme::RsaPkcs1,
            PublicKey::P256(_) | PublicKey::P384(_) => Scheme::Ecdsa,
            _ => bail!("il certificato ha una chiave che OpenSlate non sa usare"),
        };
        if self.public.verify(scheme, alg, &digest, &sig).unwrap_or(false) {
            return Ok(sig);
        }
        bail!("la firma arrivata da Aruba non corrisponde al tuo certificato: il documento non è stato firmato")
    }
}

impl pdfcraft_sign::keys::ExternalKey for RemoteKey {
    fn sign(&self, alg: DigestAlg, msg: &[u8]) -> Result<Vec<u8>, pdfcraft_sign::SignError> {
        self.checked(alg, msg).map_err(|e| {
            let text = e.to_string();
            *self.error.lock().unwrap() = Some(e);
            pdfcraft_sign::SignError::Crypto(text)
        })
    }
}

/// La data della firma come la vuole il PDF (`D:AAAAMMGGhhmmss+hh'mm'`).
fn pdf_date(now: chrono::DateTime<chrono::Local>) -> String {
    let off = now.offset().local_minus_utc();
    let (sign, off) = if off < 0 { ('-', -off) } else { ('+', off) };
    format!("{}{sign}{:02}'{:02}'", now.format("D:%Y%m%d%H%M%S"), off / 3600, off % 3600 / 60)
}

/// Dove si vede la firma digitale: pagina (da 0) e riquadro in frazioni della
/// pagina vista (x0, y0, x1, y1 dall'alto a sinistra).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Visible {
    pub page: usize,
    pub frac: [f32; 4],
}

/// Misure del riquadro della firma digitale, in punti.
const BOX_W: f32 = 210.0;
const BOX_H: f32 = 58.0;
/// Margine dal bordo della pagina e dalla firma grafica, in frazioni.
const MARGIN: f32 = 0.03;
const GAP: f32 = 0.008;

/// Il riquadro su una pagina di `size` punti: sotto la firma grafica e il timbro
/// (`ink`, frazioni), o sopra se sotto non c'è posto; senza inchiostro in basso a destra.
pub fn visible_box(size: (f32, f32), ink: Option<[f32; 4]>) -> [f32; 4] {
    let (w, h) = ((BOX_W / size.0.max(1.0)).min(1.0 - 2.0 * MARGIN), (BOX_H / size.1.max(1.0)).min(1.0 - 2.0 * MARGIN));
    let Some([x0, y0, x1, y1]) = ink else {
        let (r, b) = (1.0 - MARGIN, 1.0 - MARGIN);
        return [r - w, b - h, r, b];
    };
    let left = ((x0 + x1) / 2.0 - w / 2.0).clamp(MARGIN, 1.0 - MARGIN - w);
    let top = if y1 + GAP + h <= 1.0 - MARGIN {
        y1 + GAP
    } else if y0 - GAP - h >= MARGIN {
        y0 - GAP - h
    } else {
        1.0 - MARGIN - h
    };
    [left, top, left + w, top + h]
}

/// Dove la pagina è già occupata (testo, loghi, immagini, inchiostro): una
/// griglia di celle sulla pagina vista, `true` dove c'è qualcosa.
pub struct Busy {
    cols: usize,
    rows: usize,
    cells: Vec<bool>,
}

/// Quante celle in larghezza (circa 5 punti su un A4).
const COLS: usize = 120;

impl Busy {
    /// Dall'immagine della pagina (RGBA premoltiplicato, sfondo bianco o
    /// trasparente): occupato dove un pixel è scuro. Le filigrane chiare no.
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Busy {
        let (w, h) = (width.max(1) as usize, height.max(1) as usize);
        let cols = COLS.min(w);
        let rows = ((h * cols) / w).max(1);
        let mut cells = vec![false; cols * rows];
        for (i, px) in rgba.as_chunks::<4>().0.iter().enumerate().take(w * h) {
            // su bianco: il colore premoltiplicato più il bianco che resta
            let bg = 255 - px[3] as u32;
            let lum = (px[0] as u32 + bg) * 30 + (px[1] as u32 + bg) * 59 + (px[2] as u32 + bg) * 11;
            if lum < 200 * 100 {
                let (x, y) = (i % w, i / w);
                cells[(y * rows / h) * cols + x * cols / w] = true;
            }
        }
        Busy { cols, rows, cells }
    }

    /// Occupa anche il riquadro `frac` (la firma grafica e il timbro).
    pub fn mark(&mut self, frac: [f32; 4]) {
        let (c0, r0, c1, r1) = self.span(frac);
        for r in r0..r1 {
            self.cells[r * self.cols + c0..r * self.cols + c1].fill(true);
        }
    }

    /// Le celle (colonne e righe, fine esclusa) che toccano `frac`.
    fn span(&self, [x0, y0, x1, y1]: [f32; 4]) -> (usize, usize, usize, usize) {
        let cell = |v: f32, n: usize, up: bool| -> usize {
            let v = v.clamp(0.0, 1.0) * n as f32;
            (if up { v.ceil() } else { v.floor() } as usize).min(n)
        };
        let c0 = cell(x0, self.cols, false);
        let r0 = cell(y0, self.rows, false);
        (c0, r0, cell(x1, self.cols, true).max(c0), cell(y1, self.rows, true).max(r0))
    }
}

/// Il riquadro della firma digitale dove la pagina è libera, il più vicino
/// possibile a dove andrebbe (`visible_box`: sotto la firma grafica, o in basso
/// a destra). Se non c'è posto libero, quello di `visible_box`.
pub fn free_box(size: (f32, f32), ink: Option<[f32; 4]>, busy: &Busy) -> [f32; 4] {
    let want = visible_box(size, ink);
    let (bw, bh) = (want[2] - want[0], want[3] - want[1]);
    let (cols, rows) = (busy.cols, busy.rows);
    // somme per rettangoli: quante celle occupate in un riquadro, subito
    let at = |r: usize, c: usize| r * (cols + 1) + c;
    let mut sum = vec![0u32; (cols + 1) * (rows + 1)];
    for r in 0..rows {
        for c in 0..cols {
            sum[at(r + 1, c + 1)] = busy.cells[r * cols + c] as u32 + sum[at(r, c + 1)] + sum[at(r + 1, c)] - sum[at(r, c)];
        }
    }
    let count = |(c0, r0, c1, r1): (usize, usize, usize, usize)| sum[at(r1, c1)] + sum[at(r0, c0)] - sum[at(r0, c1)] - sum[at(r1, c0)];
    // un filo di margine attorno, perché non tocchi il testo
    let pad = 1.0 / cols as f32;
    let (cx, cy) = ((want[0] + want[2]) / 2.0, (want[1] + want[3]) / 2.0);
    let mut best: Option<(f32, [f32; 4])> = None;
    let (step_x, step_y) = (1.0 / cols as f32, 1.0 / rows as f32);
    let mut y = MARGIN;
    while y + bh <= 1.0 - MARGIN + 1e-4 {
        let mut x = MARGIN;
        while x + bw <= 1.0 - MARGIN + 1e-4 {
            let b = [x, y, x + bw, y + bh];
            let (dx, dy) = ((x + bw / 2.0 - cx) * size.0, (y + bh / 2.0 - cy) * size.1);
            let d = dx * dx + dy * dy;
            if best.is_none_or(|(bd, _)| d < bd) && count(busy.span([b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad])) == 0 {
                best = Some((d, b));
            }
            x += step_x;
        }
        y += step_y;
    }
    best.map_or(want, |(_, b)| b)
}

/// Il riquadro in coordinate PDF della pagina `at.page` (ultima pagina se è oltre).
fn pdf_rect(pdf: &[u8], at: Option<Visible>) -> Result<(usize, [f64; 4])> {
    let pages = crate::pdfdoc::pages_from_bytes(pdf).map_err(|e| anyhow!("il PDF non si apre: {e:#}"))?;
    let last = pages.len().checked_sub(1).ok_or_else(|| anyhow!("il PDF non ha pagine"))?;
    let page = at.map_or(last, |v| v.page.min(last));
    let pg = pages[page];
    let [u0, v0, u1, v1] = match at {
        Some(v) => v.frac,
        None => visible_box(pg.display_size(), None),
    };
    let (ax, ay) = pg.to_user(u0, v0);
    let (bx, by) = pg.to_user(u1, v1);
    Ok((page, [ax.min(bx) as f64, ay.min(by) as f64, ax.max(bx) as f64, ay.max(by) as f64]))
}

/// Il sigillo di ceralacca con un margine trasparente a sinistra, largo quanto
/// nella metà sinistra del riquadro resta oltre il sigillo. `pdfcraft_sign`
/// infatti centra il disegno in quella metà (la metà di [`BOX_W`], tolto un
/// bordo del 6% di [`BOX_H`]): il sigillo, quasi quadrato, restava a più di un
/// centimetro dalle parole; così il suo bordo destro arriva accanto a loro.
fn seal_image() -> (u32, u32, Vec<u8>) {
    let (w, h, px) = crate::ceralacca::seal_rgba(192);
    let pad = (BOX_H * 0.06).clamp(1.0, 6.0);
    let half = (((BOX_W / 2.0 - 2.0 * pad) / (BOX_H - 2.0 * pad)) * h as f32).round() as u32;
    let mut rgba = Vec::with_capacity((half * h * 4) as usize);
    for row in px.chunks(w as usize * 4) {
        rgba.extend(std::iter::repeat_n(0, (half - w) as usize * 4));
        rgba.extend_from_slice(row);
    }
    (half, h, rgba)
}

/// Firma `pdf` (PAdES, con il riquadro visibile in `at`) con `signer` e il
/// certificato `cert`. Il PDF firmato comincia con i byte di quello dato: la
/// firma si aggiunge in fondo, il documento resta com'era.
fn sign_with(pdf: &[u8], cert: &RemoteCert, signer: Box<dyn HashSigner>, at: Option<Visible>) -> Result<Vec<u8>> {
    let certificate = Certificate::parse(&cert.der).map_err(|e| anyhow!("il certificato di Aruba non si legge: {e}"))?;
    let error = Arc::new(Mutex::new(None));
    let key = RemoteKey { signer, public: certificate.public_key.clone(), error: error.clone() };
    let id = DigitalId { key: PrivateKey::external(certificate.public_key.clone(), Arc::new(key)), certificate, chain: Vec::new(), friendly_name: None };
    let doc = pdfcraft_cos::Document::open(Arc::new(pdf.to_vec())).map_err(|e| anyhow!("il PDF non si apre: {e}"))?;
    // la firma si vede: «Firmato digitalmente da …» con la data
    let (page, rect) = pdf_rect(pdf, at)?;
    let labels = pdfcraft_sign::pdf::AppearanceLabels {
        signed_by: crate::i18n::t("Firmato digitalmente da").into(),
        date: crate::i18n::t("Data: ").into(),
        ..Default::default()
    };
    // a sinistra il sigillo di ceralacca, a destra chi ha firmato e quando
    let (sw, sh, seal) = seal_image();
    let graphic = pdfcraft_sign::Graphic::Image { width: sw, height: sh, rgba: Arc::new(seal) };
    let opts = pdfcraft_sign::pdf::SignOptions {
        date: pdf_date(chrono::Local::now()),
        page,
        rect: Some(rect),
        appearance_labels: labels,
        graphic: Some(graphic),
        ..Default::default()
    };
    let out = pdfcraft_sign::pdf::sign(&doc, &id, &opts).map_err(|e| error.lock().unwrap().take().unwrap_or_else(|| anyhow!("firma del PDF: {e}")))?;
    if !out.starts_with(pdf) {
        bail!("il PDF firmato non contiene più il documento com'era: non lo salvo");
    }
    Ok(out)
}

/// Firma `pdf` con la firma remota di Aruba: una firma, un codice OTP.
/// `at`: dove si vede (`None`: in basso a destra dell'ultima pagina).
pub fn sign_pdf(t: Arc<dyn Transport>, pdf: &[u8], acc: &Account, password: &str, otp: &str, cert: &RemoteCert, at: Option<Visible>) -> Result<Vec<u8>> {
    let signer = arss(t, acc, password, otp, cert)?;
    sign_with(pdf, cert, Box::new(signer), at).context("firma digitale")
}

fn arss(t: Arc<dyn Transport>, acc: &Account, password: &str, otp: &str, cert: &RemoteCert) -> Result<Arss> {
    let otp: String = otp.chars().filter(|c| !c.is_whitespace()).collect();
    if otp.len() < 6 || otp.len() > 8 || !otp.chars().all(|c| c.is_ascii_digit()) {
        bail!("il codice OTP sono 6–8 cifre (quelle dell'app Aruba OTP)");
    }
    Ok(Arss { t, acc: acc.clone(), password: password.to_string(), otp, cert_id: cert.id.clone() })
}

/// La busta CAdES `.p7m` di `content` (un Word o un altro file che non sia un PDF).
fn p7m_with(content: &[u8], cert: &RemoteCert, signer: Box<dyn HashSigner>) -> Result<Vec<u8>> {
    let certificate = Certificate::parse(&cert.der).map_err(|e| anyhow!("il certificato di Aruba non si legge: {e}"))?;
    let key = RemoteKey { signer, public: certificate.public_key.clone(), error: Default::default() };
    crate::cades::attached(content, &certificate, chrono::Utc::now(), |attrs| key.checked(DigestAlg::Sha256, attrs))
}

/// Firma `content` in CAdES con la firma remota di Aruba: il file `.p7m` (il
/// documento dentro, la firma non si vede sulla pagina).
pub fn sign_p7m(t: Arc<dyn Transport>, content: &[u8], acc: &Account, password: &str, otp: &str, cert: &RemoteCert) -> Result<Vec<u8>> {
    let signer = arss(t, acc, password, otp, cert)?;
    p7m_with(content, cert, Box::new(signer)).context("firma digitale")
}

/// Dove scrivere il PDF firmato digitalmente: accanto all'originale,
/// `nome-firmato-digitalmente.pdf` (o con un numero se c'è già).
pub fn signed_path(src: &std::path::Path) -> std::path::PathBuf {
    let dir = src.parent().unwrap_or(std::path::Path::new("."));
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("documento");
    let mut p = dir.join(format!("{stem}-firmato-digitalmente.pdf"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem}-firmato-digitalmente-{n}.pdf"));
        n += 1;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un certificato e la sua chiave, fatti qui.
    fn identity_pair() -> (RemoteCert, PrivateKey) {
        let key = PrivateKey::generate_rsa(2048).unwrap();
        let name = pdfcraft_sign::Name::build("Mario Rossi", "", "", "", "IT");
        let from = pdfcraft_sign::Time { year: 2025, month: 1, day: 1, hour: 0, minute: 0, second: 0 };
        let cert = Certificate::self_signed(&name, &key, from, 3, &[7]).unwrap();
        (RemoteCert { id: "NEW_2025:abc-AS0".into(), der: cert.raw.clone(), holder: "Mario Rossi".into() }, key)
    }

    /// Un Aruba finto: firma con la chiave vera (e ricorda che cosa gli è arrivato).
    struct Fake {
        key: PrivateKey,
        got: Arc<Mutex<Vec<Vec<u8>>>>,
        wrong: bool,
    }

    impl HashSigner for Fake {
        fn sign(&self, alg: DigestAlg, msg: &[u8], digest: &[u8]) -> Result<Vec<u8>> {
            self.got.lock().unwrap().push(digest.to_vec());
            let m: &[u8] = if self.wrong { b"altro" } else { msg };
            Ok(self.key.sign(alg, m)?)
        }
    }

    fn pdf() -> Vec<u8> {
        let tmp = std::env::temp_dir().join(format!("openslate-fd-{}.pdf", std::process::id()));
        crate::pdfdoc::image_pdf(&tmp, 2, 2, &[255; 12], 595.0, 842.0).unwrap();
        std::fs::read(tmp).unwrap()
    }

    #[test]
    fn firma_e_si_verifica() {
        let (cert, key) = identity_pair();
        let got = Arc::new(Mutex::new(Vec::new()));
        let src = pdf();
        let at = Visible { page: 0, frac: visible_box((595.0, 842.0), Some([0.6, 0.8, 0.9, 0.86])) };
        let out = sign_with(&src, &cert, Box::new(Fake { key, got: got.clone(), wrong: false }), Some(at)).unwrap();
        // la firma si vede: un widget con il suo aspetto, nel riquadro voluto
        let tail = String::from_utf8_lossy(&out[src.len()..]).into_owned();
        assert!(tail.contains("/Widget") && tail.contains("/AP"), "{tail}");
        // il sigillo col margine trasparente: largo quanto la metà sinistra del riquadro
        assert!(tail.contains("/Width 434"), "{tail}");
        assert!(out.starts_with(&src) && out.len() > src.len());
        // ad Aruba è andata una sola impronta SHA-256, non il documento
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].len(), 32);
        let doc = pdfcraft_cos::Document::open(Arc::new(out.clone())).unwrap();
        let trust = pdfcraft_sign::pdf::TrustStore { certs: vec![Certificate::parse(&cert.der).unwrap()] };
        let sigs = pdfcraft_sign::pdf::list(&doc, &out, &trust);
        assert_eq!(sigs.len(), 1);
        let s = &sigs[0];
        assert!(s.signed && s.sub_filter.as_deref() == Some("ETSI.CAdES.detached"), "{s:?}");
        assert_eq!(s.status, pdfcraft_sign::pdf::Status::Valid, "{:?}", s.details);
    }

    #[test]
    fn riquadro_sotto_la_firma_o_sopra() {
        let a4 = (595.0, 842.0);
        // sotto la firma, centrato su di essa
        let b = visible_box(a4, Some([0.6, 0.7, 0.9, 0.78]));
        assert!(b[1] > 0.78 && b[3] <= 0.97 && ((b[0] + b[2]) / 2.0 - 0.75).abs() < 1e-4, "{b:?}");
        // in fondo alla pagina: sopra
        let b = visible_box(a4, Some([0.6, 0.88, 0.9, 0.95]));
        assert!(b[3] < 0.88, "{b:?}");
        // senza firma: in basso a destra; mai fuori dalla pagina
        let b = visible_box(a4, None);
        assert!(b[2] <= 0.97 && b[3] <= 0.97 && b[0] > 0.5 && b[1] > 0.8, "{b:?}");
        let b = visible_box(a4, Some([0.95, 0.5, 1.0, 0.55]));
        assert!(b[0] >= 0.03 && b[2] <= 0.97, "{b:?}");
    }

    #[test]
    fn p7m_si_verifica_con_openssl() {
        let (cert, key) = identity_pair();
        let got = Arc::new(Mutex::new(Vec::new()));
        let content = b"PK\x03\x04 un docx finto, con dentro firma e timbro".to_vec();
        let p7m = p7m_with(&content, &cert, Box::new(Fake { key, got: got.clone(), wrong: false })).unwrap();
        assert_eq!(got.lock().unwrap().len(), 1);
        let ssl = ["/opt/homebrew/bin/openssl", "/usr/local/bin/openssl", "/usr/bin/openssl"].into_iter().find(|p| std::path::Path::new(p).exists());
        let Some(ssl) = ssl else { return };
        let dir = std::env::temp_dir().join(format!("openslate-p7m-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (inp, out, ca) = (dir.join("x.docx.p7m"), dir.join("x.docx"), dir.join("ca.pem"));
        std::fs::write(&inp, &p7m).unwrap();
        use base64::Engine;
        let pem = format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", base64::engine::general_purpose::STANDARD.encode(&cert.der));
        std::fs::write(&ca, pem).unwrap();
        let o = std::process::Command::new(ssl)
            .args(["cms", "-verify", "-binary", "-inform", "DER", "-purpose", "any", "-in"])
            .arg(&inp)
            .arg("-CAfile")
            .arg(&ca)
            .arg("-out")
            .arg(&out)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(std::fs::read(&out).unwrap(), content);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn riquadro_dove_la_pagina_e_libera() {
        let a4 = (595.0, 842.0);
        // pagina bianca con una riga di testo in fondo a destra (dove andrebbe)
        let (w, h) = (240u32, 340u32);
        let mut px = vec![255u8; (w * h * 4) as usize];
        for y in 300..330 {
            for x in 120..235 {
                px[((y * w + x) * 4) as usize..][..3].fill(0);
            }
        }
        let busy = Busy::from_rgba(w, h, &px);
        let b = free_box(a4, None, &busy);
        let text = [120.0 / 240.0, 300.0 / 340.0, 235.0 / 240.0, 330.0 / 340.0];
        let overlap = b[0] < text[2] && text[0] < b[2] && b[1] < text[3] && text[1] < b[3];
        assert!(!overlap, "{b:?}");
        // resta in basso, appena sopra il testo
        assert!(b[3] <= text[1] && b[1] > 0.7, "{b:?}");
        // la firma grafica segnata come occupata: il riquadro le va sotto, senza toccarla
        let mut busy = Busy::from_rgba(w, h, &vec![255u8; (w * h * 4) as usize]);
        let ink = [0.55, 0.5, 0.9, 0.6];
        busy.mark(ink);
        let b = free_box(a4, Some(ink), &busy);
        assert!(b[1] >= 0.6 && b[1] < 0.65, "{b:?}");
    }

    /// Prova a mano: `FD_PDF=x.pdf FD_PNG=ultima-pagina.png cargo test -- --ignored su_un_pdf`
    /// firma (con un certificato finto) e scrive `/tmp/fd-prova.pdf`.
    #[test]
    #[ignore]
    fn su_un_pdf() {
        let (Ok(pdf), Ok(png)) = (std::env::var("FD_PDF"), std::env::var("FD_PNG")) else { return };
        let src = std::fs::read(pdf).unwrap();
        let pages = crate::pdfdoc::pages_from_bytes(&src).unwrap();
        let page = pages.len() - 1;
        let pm = tiny_skia::Pixmap::load_png(png).unwrap();
        let busy = Busy::from_rgba(pm.width(), pm.height(), pm.data());
        let frac = free_box(pages[page].display_size(), None, &busy);
        let (cert, key) = identity_pair();
        let out = sign_with(&src, &cert, Box::new(Fake { key, got: Default::default(), wrong: false }), Some(Visible { page, frac })).unwrap();
        std::fs::write("/tmp/fd-prova.pdf", out).unwrap();
    }

    #[test]
    fn firma_sbagliata_non_entra() {
        let (cert, key) = identity_pair();
        let err = sign_with(&pdf(), &cert, Box::new(Fake { key, got: Default::default(), wrong: true }), None).unwrap_err();
        assert!(err.to_string().contains("non corrisponde"), "{err:#}");
    }

    struct Canned(String, Mutex<Vec<String>>);
    impl Transport for Canned {
        fn post(&self, body: &str) -> Result<String> {
            self.1.lock().unwrap().push(body.to_string());
            Ok(self.0.clone())
        }
    }

    fn soap(inner: &str) -> String {
        format!("<S:Envelope xmlns:S=\"http://schemas.xmlsoap.org/soap/envelope/\"><S:Body><ns2:r xmlns:ns2=\"{NS}\"><return>{inner}</return></ns2:r></S:Body></S:Envelope>")
    }

    #[test]
    fn certificati_e_credenziali() {
        use base64::Engine;
        let (cert, _) = identity_pair();
        let v = base64::engine::general_purpose::STANDARD.encode(&cert.der);
        let t = Canned(soap(&format!("<app1><id>NEW_2025:abc-AS0</id><value>{v}</value></app1><status>OK</status>")), Default::default());
        let acc = Account::parse("mario@firma");
        let list = certificates(&t, &acc, "p<w&").unwrap();
        assert_eq!((list[0].id.as_str(), list[0].holder.as_str()), ("NEW_2025:abc-AS0", "Mario Rossi"));
        let sent = &t.1.lock().unwrap()[0];
        assert!(sent.contains("<arss:listCert><Identity><typeHSM>COSIGN</typeHSM><typeOtpAuth>firma</typeOtpAuth><user>mario</user><userPWD>p&lt;w&amp;</userPWD></Identity>"), "{sent}");
        assert!(!sent.contains("otpPwd"));
    }

    #[test]
    fn credenziali_col_codice_nella_descrizione() {
        let t = Canned(soap("<description>Error 0003 - Invalid User Credentials</description><status>KO</status>"), Default::default());
        let e = certificates(&t, &Account::parse("mario"), "segreta").unwrap_err().to_string();
        assert!(e.contains("Welcome Letter") && !e.contains("segreta"), "{e}");
    }

    #[test]
    fn otp_sbagliato_in_parole_senza_segreti() {
        let t = Arc::new(Canned(soap("<description>OTP 12345678 non valido</description><return_code>0004</return_code><status>KO</status>"), Default::default()));
        let (cert, _) = identity_pair();
        let s = Arss { t: t.clone(), acc: Account::parse("mario"), password: "segreta".into(), otp: "12345678".into(), cert_id: cert.id.clone() };
        let e = s.sign(DigestAlg::Sha256, b"x", &[0; 32]).unwrap_err().to_string();
        assert!(e.contains("OTP sbagliato") && !e.contains("12345678") && !e.contains("segreta"), "{e}");
        let sent = &t.1.lock().unwrap()[0];
        assert!(sent.contains("<SignHashRequest><certID>NEW_2025:abc-AS0</certID><hash>AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=</hash><hashtype>SHA256</hashtype><identity><otpPwd>12345678</otpPwd>"), "{sent}");
        assert_eq!(Account::parse("mario").domain, "firma");
    }

    #[test]
    fn otp_solo_cifre() {
        let (cert, _) = identity_pair();
        let t: Arc<dyn Transport> = Arc::new(Canned(String::new(), Default::default()));
        assert!(sign_pdf(t, b"%PDF", &Account::parse("m"), "p", "12ab", &cert, None).unwrap_err().to_string().contains("6–8 cifre"));
    }
}
