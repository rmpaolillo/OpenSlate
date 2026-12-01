//! La finestra «Firma digitale»: firma un PDF con la firma remota di Aruba
//! (vedi `crate::firmadigitale`). Si firma il documento aperto, con la firma
//! grafica e il timbro già messi: un PDF in PAdES (la firma si vede sulla
//! pagina), un Word o un altro file in CAdES (il `.p7m`). La firma digitale va
//! per ultima: dopo, il file non si tocca. Senza un documento aperto si sceglie
//! un PDF già salvato.

use super::{Action, App};
use crate::firmadigitale::{self, Account};
use crate::i18n;
use eframe::egui;
use egui_phosphor::regular as ic;
use std::path::PathBuf;

/// La finestra aperta.
#[derive(Default)]
pub(super) struct FirmaForm {
    /// Il documento aperto da firmare: id, titolo e formato in cui si salva
    /// (`pdf` → PAdES, gli altri → `.p7m`). Ha la precedenza su `pdf`.
    doc: Option<(String, String, String)>,
    pdf: Option<PathBuf>,
    account: String,
    password: String,
    otp: String,
    busy: bool,
    error: Option<String>,
    /// Il cursore va nel primo campo vuoto, una volta sola.
    focused: bool,
}

/// Cosa si firma.
enum Job {
    /// Un PDF già salvato: il firmato gli va accanto.
    File(PathBuf),
    /// Il documento aperto, con i suoi tratti, salvato in `dst`.
    Doc { id: String, ext: String, view: crate::scene::View, pad: crate::stroke::Drawing, dst: PathBuf },
}

/// Cosa fa la finestra.
pub(super) enum FirmaAction {
    Open,
    PickPdf,
    Sign,
    Close,
}

impl App {
    pub(super) fn apply_firma(&mut self, a: FirmaAction) {
        match a {
            FirmaAction::Open => {
                // il documento aperto; se no l'ultimo PDF salvato, se c'è
                let doc = self.docui.doc.as_ref().map(|d| (d.id.clone(), d.title.clone(), d.signed_ext()));
                let pdf = if doc.is_some() { None } else { self.docui.last_export.clone().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) && p.exists()) };
                self.docui.firma = Some(FirmaForm { doc, pdf, account: self.settings.aruba_account.clone(), ..Default::default() });
            }
            FirmaAction::PickPdf => {
                if let Some(p) = super::sysdlg::pick_file(i18n::t("Il PDF da firmare digitalmente"), "PDF", &["pdf"]) {
                    if let Some(f) = &mut self.docui.firma {
                        f.pdf = Some(p);
                        f.doc = None;
                        f.error = None;
                    }
                }
            }
            FirmaAction::Close => {
                if self.docui.firma.as_ref().is_some_and(|f| !f.busy) {
                    self.docui.firma = None;
                }
            }
            FirmaAction::Sign => {
                let Some(f) = &self.docui.firma else { return };
                // il documento aperto: si salva qui e si sceglie dove mettere il PDF firmato
                let job = match (f.doc.clone(), f.pdf.clone()) {
                    (Some((id, title, ext)), _) => {
                        self.save_doc();
                        let stem = super::file_stem(&title);
                        let dst = if ext == "pdf" {
                            super::savedlg::save_file(&mut self.settings, "Salva il PDF firmato digitalmente", &format!("{stem}-firmato-digitalmente"), "PDF", "pdf")
                        } else {
                            // contratto.docx → contratto-firmato.docx.p7m
                            super::savedlg::save_file(&mut self.settings, "Salva il documento firmato digitalmente (.p7m)", &format!("{stem}-firmato.{ext}"), "File firmato P7M", "p7m")
                        };
                        let Some(dst) = dst else { return };
                        let (view, pad) = {
                            let s = self.hub.lock();
                            (s.view, s.drawing.clone())
                        };
                        Job::Doc { id, ext, view, pad, dst }
                    }
                    (None, Some(src)) => Job::File(src),
                    (None, None) => return,
                };
                let Some(f) = &mut self.docui.firma else { return };
                let acc = Account::parse(&f.account);
                self.settings.aruba_account = acc.label();
                self.settings.save();
                f.account = acc.label();
                f.busy = true;
                f.error = None;
                let (password, otp) = (f.password.clone(), std::mem::take(&mut f.otp));
                self.status = "Firma digitale: chiedo ad Aruba…".into();
                let tx = self.evt_tx.clone();
                std::thread::spawn(move || {
                    let r = (|| -> anyhow::Result<PathBuf> {
                        // i byte da firmare; `Some(at)`: PDF (PAdES, la firma si vede in `at`)
                        let (bytes, dst, pades) = match job {
                            Job::File(src) => (std::fs::read(&src)?, firmadigitale::signed_path(&src), Some(None)),
                            // il documento con firma grafica e timbro, in un file di passaggio
                            Job::Doc { id, ext, view, pad, dst } => {
                                let tmp = std::env::temp_dir().join(format!("openslate-firma-{}.{ext}", std::process::id()));
                                let d = crate::document::Document::open_for(&id, crate::document::geom_for(view, &pad))?;
                                let r = d.export_signed(view, &pad, &tmp).and_then(|_| Ok(std::fs::read(&tmp)?));
                                let _ = std::fs::remove_file(&tmp);
                                let pades = (ext == "pdf").then(|| Some(d.digital_sign_box(view, &pad)));
                                (r?, dst, pades)
                            }
                        };
                        let t: std::sync::Arc<dyn firmadigitale::Transport> = std::sync::Arc::new(firmadigitale::Https);
                        let certs = firmadigitale::certificates(&*t, &acc, &password)?;
                        let out = match pades {
                            Some(at) => firmadigitale::sign_pdf(t, &bytes, &acc, &password, &otp, &certs[0], at)?,
                            None => firmadigitale::sign_p7m(t, &bytes, &acc, &password, &otp, &certs[0])?,
                        };
                        crate::web::write_atomic(&dst, &out)?;
                        Ok(dst)
                    })();
                    let _ = tx.send(crate::actor::UiEvent::DigitalSigned(r.map_err(|e| format!("{e:#}"))));
                });
            }
        }
    }

    /// Com'è andata la firma digitale.
    pub(super) fn on_digital_signed(&mut self, r: Result<PathBuf, String>) {
        match r {
            Ok(p) => {
                self.docui.firma = None;
                crate::settings::run_hook(&self.settings.hook, &p.to_string_lossy());
                // un PDF si apre; un .p7m serve un lettore apposito: si apre la cartella
                let is_pdf = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
                match p.parent().filter(|_| !is_pdf) {
                    Some(dir) => crate::platform::open(dir),
                    None => crate::platform::open(&p),
                }
                self.status = format!("Firmato digitalmente: {}", p.display());
                self.docui.last_export = Some(p);
            }
            Err(e) => {
                self.status = format!("⚠ {e}");
                if let Some(f) = &mut self.docui.firma {
                    f.busy = false;
                    f.error = Some(e);
                }
            }
        }
    }

    pub(super) fn firma_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(f) = &mut self.docui.firma else { return };
        let mut act = None;
        let mut open = true;
        egui::Window::new(i18n::t("Firma digitale (Aruba)"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                if f.doc.as_ref().is_some_and(|d| d.2 != "pdf") {
                    ui.label(i18n::t("Firma CAdES con la tua firma remota Aruba: il documento diventa un file .p7m, con dentro il documento e la firma. La firma non si vede sulla pagina; per rileggerlo basta aprirlo in OpenSlate (trascinalo sulla finestra, o Cmd+O), che estrae il documento e dice chi l'ha firmato. Ad Aruba va solo l'impronta del documento, non il file."));
                } else {
                    ui.label(i18n::t("Firma PAdES con la tua firma remota Aruba. Ad Aruba va solo l'impronta del documento, non il file. Fallo per ultimo: dopo la firma digitale il PDF non va più modificato."));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let name = match &f.doc {
                        Some((_, title, _)) => Some(format!("{title} {}", i18n::t("(aperto, con firma e timbro)"))),
                        None => f.pdf.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()),
                    };
                    ui.label(format!("{} {}", ic::FILE_PDF, name.as_deref().unwrap_or(i18n::t("nessun PDF scelto"))));
                    let pick = if f.doc.is_some() { i18n::t("Un altro PDF…") } else { i18n::t("Scegli…") };
                    if ui.add_enabled(!f.busy, egui::Button::new(pick)).clicked() {
                        act = Some(FirmaAction::PickPdf);
                    }
                });
                ui.add_space(4.0);
                egui::Grid::new("firma_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                    ui.label(i18n::t("Utente"));
                    let a = ui.add_enabled(!f.busy, egui::TextEdit::singleline(&mut f.account).hint_text("utente@firma").desired_width(240.0));
                    ui.end_row();
                    ui.label(i18n::t("Password"));
                    let p = ui.add_enabled(!f.busy, egui::TextEdit::singleline(&mut f.password).password(true).desired_width(240.0));
                    ui.end_row();
                    ui.label(i18n::t("Codice OTP"));
                    let o = ui.add_enabled(!f.busy, egui::TextEdit::singleline(&mut f.otp).hint_text(i18n::t("dall'app Aruba OTP")).desired_width(120.0));
                    ui.end_row();
                    if !f.focused {
                        f.focused = true;
                        let first = if f.account.trim().is_empty() { a } else if f.password.is_empty() { p } else { o };
                        first.request_focus();
                    }
                });
                ui.small(i18n::t("Utente e password della firma remota, non quelli del SelfCare o della PEC: l'utente è nella Welcome Letter di Aruba. Scrivilo come utente@dominio (se l'hai comprata su pec.it il dominio è «firma»). La password e l'OTP non vengono salvati."));
                if let Some(e) = &f.error {
                    ui.add_space(4.0);
                    ui.colored_label(egui::Color32::from_rgb(200, 40, 40), e);
                }
                ui.add_space(6.0);
                let ready = !f.busy && (f.doc.is_some() || f.pdf.is_some()) && !f.account.trim().is_empty() && !f.password.is_empty() && f.otp.trim().len() >= 6;
                ui.horizontal(|ui| {
                    let label = if f.busy { i18n::tf(format!("{} Firmo…", ic::HOURGLASS)) } else { i18n::tf(format!("{} Firma", ic::SEAL_CHECK)) };
                    if ui.add_enabled(ready, egui::Button::new(label)).clicked() || (ready && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        act = Some(FirmaAction::Sign);
                    }
                    if ui.add_enabled(!f.busy, egui::Button::new(i18n::tf(format!("{} Annulla", ic::X)))).clicked() {
                        act = Some(FirmaAction::Close);
                    }
                });
            });
        if !open {
            act = Some(FirmaAction::Close);
        }
        if let Some(a) = act {
            actions.push(Action::Firma(a));
        }
    }
}
