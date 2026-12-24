//! Kart ailesinin ortak, saf (arayüzsüz) hesapları: kapaktan renk (`color`), şarkı dalgasından
//! çubuk ve yol (`wave`), metin sığdırma (`fit`), çizim listesi (`draw`) ve kart yerleşimleri
//! (`lyrics` söz, `year` yıl, `share` şarkı/liste/hafta/ay). `trace` yılın izinin geometrisi,
//! `story` yıl özetinin slaytları, `motion` hareketi, `when` tarih ve sayı biçimleridir. `paint` listeyi pencereden bağımsız bir yüzeyde PNG'ye
//! çizer. Mini oynatıcı ve paylaşım kartları aynı kuralları kullanır; ölçüler tasarım
//! sözleşmesindendir.

pub mod color;
pub mod draw;
pub mod fit;
pub mod lyrics;
pub mod motion;
pub mod paint;
pub mod share;
pub mod story;
pub mod trace;
pub mod wave;
pub mod when;
pub mod year;
