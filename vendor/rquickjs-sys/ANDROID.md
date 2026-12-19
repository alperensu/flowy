rquickjs-sys 0.9.0 (crates.io) kopyası. Tek değişiklik: `src/bindings/x86_64-linux-android.rs` ve
`src/bindings/aarch64-linux-android.rs` eklendi (aynı mimarinin `*-unknown-linux-gnu` bağlamalarının kopyası;
QuickJS yapıları libc türlerine bağlı değil). Neden: Windows derleme makinesinde bindgen/libclang yok.
