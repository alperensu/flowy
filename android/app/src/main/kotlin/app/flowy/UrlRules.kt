package app.flowy

/**
 * Tarayıcıda açılacak adres kuralı. Rust `flowy-app::android_platform::is_safe_http_url` ile
 * BİREBİR aynı algoritma (iki yerde aynı karar: çift savunma tutarlı kalsın):
 *  - 1..2048 karakter, her karakter ASCII görünür (0x21..0x7E): boşluk, denetim, ASCII dışı yok;
 *  - ters eğik çizgi yok; şema yalnız `http://` ya da `https://` (büyük/küçük harf fark etmez);
 *  - otorite (ilk `/ ? #` öncesi) boş değil, `@` (kullanıcı bilgisi) yok;
 *  - ana makine: etiketler boş değil (tek sondaki nokta serbest), yalnız harf/rakam/`-`/`.`,
 *    ya da köşeli parantezli IPv6 (hex, `:`, `.`); port varsa 1..65535 rakamlar, boş port yok.
 * Saf Kotlin (Android sınıfı yok): hata ayıklama öz sınamasında tablo ile sınanır.
 */
internal object UrlRules {
    const val MAX_URL = 2048

    fun isSafeHttpUrl(url: String): Boolean {
        if (url.isEmpty() || url.length > MAX_URL) return false
        if (!url.all { it in '\u0021'..'\u007E' } || url.contains('\\')) return false
        val rest = when {
            url.startsWith("https://", ignoreCase = true) -> url.substring(8)
            url.startsWith("http://", ignoreCase = true) -> url.substring(7)
            else -> return false
        }
        val authority = rest.takeWhile { it != '/' && it != '?' && it != '#' }
        if (authority.isEmpty() || authority.contains('@')) return false
        val host: String
        val port: String?
        if (authority.startsWith("[")) {
            val end = authority.indexOf(']')
            if (end < 2) return false
            val inner = authority.substring(1, end)
            if (!inner.contains(':') || !inner.all { isHex(it) || it == ':' || it == '.' }) return false
            val tail = authority.substring(end + 1)
            port = when {
                tail.isEmpty() -> null
                tail.startsWith(":") -> tail.substring(1)
                else -> return false
            }
            host = inner
        } else {
            val c = authority.lastIndexOf(':')
            if (c >= 0) {
                host = authority.substring(0, c)
                port = authority.substring(c + 1)
            } else {
                host = authority
                port = null
            }
            val h = host.removeSuffix(".")
            if (h.isEmpty() || !h.all { isAlnum(it) || it == '.' || it == '-' }) return false
            if (h.split('.').any { it.isEmpty() }) return false
        }
        if (port != null) {
            if (port.isEmpty() || port.length > 5 || !port.all { it in '0'..'9' }) return false
            if (port.toInt() !in 1..65535) return false
        }
        return true
    }

    private fun isAlnum(c: Char) = c in 'a'..'z' || c in 'A'..'Z' || c in '0'..'9'
    private fun isHex(c: Char) = c in '0'..'9' || c in 'a'..'f' || c in 'A'..'F'

    /** Hata ayıklama öz sınaması: Rust testleriyle aynı tablo; uyuşmayan satır sayısı. */
    fun selfTestMismatches(): Int {
        val good = listOf(
            "https://music.youtube.com/watch?v=abc", "http://example.com", "HTTPS://Example.com/Path",
            "HtTp://example.com", "https://localhost:8080/x", "https://[::1]/x", "https://[::1]:8443/x",
            "https://example.com?q=1", "https://example.com#f", "https://example.com./x",
            "https://192.168.1.1:65535/",
        )
        val bad = listOf(
            "", "file:///sdcard/x", "content://media/external/file/1", "intent://scan/#Intent;end",
            "javascript:alert(1)", "data:text/html,hi", "tel:112", "ftp://example.com/x", "example.com",
            "https:/example.com", "https:example.com", "https://", "https:///path", "https://:80/x",
            "https://user@example.com/", "https://music.youtube.com@evil.test/", "https://exa mple.com/",
            "https://example.com/\n", "https://example.com/\t", "https://example.com/ü",
            "https://example.com/\u202e", "https://.example.com/", "https://a..b/", "https://exa_mple.com/",
            "https://example.com:abc/", "https://example.com:/", "https://:::/", "https://[::1]evil.com/",
            "https://example.com:65536/", "https://example.com:0/", "https://example.com:123456/",
            "https://example.com\\@evil.test/", "https://[]/", "https://[zz::1]/", "https://[abc]/",
            "https://example.com/\u0000", " https://example.com", "https://example.com ",
            "xhttps://example.com", "https\u212A://example.com",
        )
        var wrong = 0
        for (u in good) if (!isSafeHttpUrl(u)) wrong++
        for (u in bad) if (isSafeHttpUrl(u)) wrong++
        if (isSafeHttpUrl("https://example.com/" + "a".repeat(MAX_URL))) wrong++
        return wrong
    }
}
