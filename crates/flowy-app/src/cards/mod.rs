//! Kart ailesinin ortak, saf (arayüzsüz) hesapları: kapaktan renk (`color`), şarkı dalgasından
//! çubuk ve yol (`wave`), metin sığdırma (`fit`), çizim listesi (`draw`) ve kart yerleşimleri
//! (`lyrics`). `paint` listeyi pencereden bağımsız bir yüzeyde PNG'ye çizer. Mini oynatıcı ve paylaşım kartları aynı
//! kuralları kullanır; ölçüler tasarım sözleşmesindendir.

pub mod color;
pub mod draw;
pub mod fit;
pub mod lyrics;
pub mod paint;
pub mod wave;
