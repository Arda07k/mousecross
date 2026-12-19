<p align="center">
  <img src="assets/logo.png" width="128" alt="MouseCross logo">
</p>

<h1 align="center">MouseCross</h1>

<p align="center">
Tek fare ve klavyeyi birden fazla Windows makinede kullan. Düşük gecikmeli, şifreli, tek binary.<br>
Mouse Without Borders / Barrier alternatifi, Rust ile yazıldı.
</p>

---

İmleci ekranın kenarına götürdüğünde (veya bir kısayola bastığında) kontrol LAN
üzerinden komşu makineye geçer; orada ters kenara ulaştığında geri gelir. Klavye,
pano ve kopyalanan dosyalar imlecin olduğu makineye gider.

## Özellikler

| | |
|---|---|
| **Fare + klavye** | Raw Input ile ham delta (ivmelenmeden bağımsız), tüm tuşlar, tekerlek, X1/X2; klavye scancode bazlı, düzenden bağımsız |
| **Kenar geçişi** | İmleci kenara dayayınca otomatik geçiş; bekleme süresi, köşe körlüğü, birincil monitör / sanal masaüstü |
| **Kenar ışığı** | İmleç bu makineye gelince hedef monitörün kenarında kısa, akan bir renk. Tıklamayı geçirir, odak çalmaz |
| **Kısayollar** | `ctrl+alt+right` → sonraki ekran, `ctrl+alt+0` → bu bilgisayar, `shift+mouse4` → belirli makine, kenar geçişini aç/kapat |
| **Pano** | Metin, dosya ve ekran görüntüsü (bitmap) ekran değişiminde taşınır |
| **iPhone** | Aynı Wi-Fi’de Safari sayfası / QR: telefondan metin veya dosya PC panosuna (ve bağlı makinelere) |
| **Eşleşme kodu** | `MC1.…` kodu: secret + adres tek yapıştırmada; yazım hatası yok |
| **Dosya kopyalama** | Explorer'da dosya veya klasör kopyala → ekran değiştir → yapıştır (varsayılan limit 256 MB) |
| **Şifreleme** | ChaCha20-Poly1305 + HKDF, paylaşılan gizli anahtar; yanlış anahtar bağlanamaz |
| **Tray ikonu** | Durum, hızlı geçiş, durdur, oyun modu, takılı tuş bırak, günlük klasörü |
| **Ayar arayüzü** | `http://127.0.0.1:24950` — shadcn dashboard, olay günlüğü, eşleşme, iPhone QR |
| **Dayanıklılık** | Tek kopya, kilitte yerele dön, boşta dönüş, Ctrl/Alt unstick, config yedeği; **Ctrl+Alt+Shift+Esc** acil çıkış |

## Kurulum

### Diğer bir Windows PC'ye (Rust yok, hiçbir şey yok)

Bu makinede bir kez paketle:

```powershell
.\scripts\package.ps1
```

Çıkan dosya: `dist\MouseCross-Setup.exe`. USB yok: `v0.4.25` gibi bir etiket push’la, Actions Setup’ı [Releases](https://github.com/Arda07k/mousecross/releases/latest) altına koyar. Her iki PC’de Ayarlar → Hakkında → **Güncelleme sayfasını aç** (veya tepsi **Güncelleme…**), `MouseCross-Setup.exe` indir, çift tık, UAC. Secret durur. Uygulama exe’yi kendi indirmez.

Sürüm **0.3.3+** Visual C++ Redistributable istemez (CRT exe içine gömülür). Daha eski Setup `VCRUNTIME140.dll` hatası verirse ya yeni Setup'ı kullan ya da o PC'ye [VC++ x64](https://aka.ms/vs/17/release/vc_redist.x64.exe) kur.

Setup.exe:

- `C:\Program Files\MouseCross` altına kopyalar (Rust / Visual Studio gerekmez)
- Güvenlik duvarı kuralını ekler
- Başlat menüsü + masaüstü kısayolu
- İstersen Windows açılışında başlatır
- İlk config'i yazar ve ayar arayüzünü açar

Kaldırma: Windows Ayarlar → Uygulamalar → MouseCross.

Tek dosya olarak da götürebilirsin: `target\release\mousecross.exe` (veya Setup'ın kurduğu kopya). Çift tıklayınca çalışır; `mousecross install` Program Files'a kurar.

### Derleme (geliştirici makinesi)

Gereksinim: [Rust](https://rustup.rs) (stable) + Visual Studio Build Tools (C++ workload).

```powershell
cargo build --release
# çıktı: target\release\mousecross.exe
```

Varsayılan derleme `requireAdministrator` manifesti gömer (yönetici pencerelerine ve
UAC ekranlarına giriş için gerekir). Geliştirme sırasında yükseltmesiz çalıştırmak için:

```powershell
cargo build --no-default-features
cargo test  --no-default-features
```

### Her makinede

1. Örnek config oluştur ve düzenle:

   ```powershell
   mousecross init            # %APPDATA%\MouseCross\config.toml yazar (rastgele secret ile)
   notepad $env:APPDATA\MouseCross\config.toml
   ```

2. `name` alanına makineye özgü bir isim ver, **aynı `secret` değerini** tüm makinelere kopyala,
   `[[peers]]` altına komşuları ekle. `edge`, **bu makinenin** ekranında komşuya giden kenardır.

   Masaüstü (`masaustu`):
   ```toml
   name = "masaustu"
   secret = "aynıAnahtar"
   [[peers]]
   name = "laptop"
   addr = "192.168.1.20:24900"
   edge = "right"
   ```

   Laptop (`laptop`):
   ```toml
   name = "laptop"
   secret = "aynıAnahtar"
   [[peers]]
   name = "masaustu"
   addr = "192.168.1.10:24900"
   edge = "left"
   ```

   İki taraf da birbirini listelemeli. Alfabetik olarak küçük isimli taraf bağlantıyı
   kurar, diğeri kabul eder (`laptop` < `masaustu`, yani laptop bağlanır).

3. Güvenlik duvarında portu aç (yönetici PowerShell):

   ```powershell
   netsh advfirewall firewall add rule name="MouseCross" dir=in action=allow protocol=TCP localport=24900 profile=private
   ```

4. Çalıştır:

   ```powershell
   mousecross run             # tray ikonu belirir; konsol penceresi açılmaz
   mousecross autostart       # oturum açılışında yönetici olarak başlat (Görev Zamanlayıcı)
   mousecross autostart --disable
   ```

   Ayarları tray menüsünden **Ayarları aç…** ile ya da tarayıcıda `http://127.0.0.1:24950`
   adresinden düzenleyebilirsin. Kenar/kısayol/pano ayarları anında uygulanır; ad, port,
   secret ve makine adresleri değişince arayüz yeniden başlatma önerir (tek tık).

   Loglar: `%APPDATA%\MouseCross\logs\`. Ayrıntı için `$env:RUST_LOG="debug"`.

## Kısayollar

`[[hotkeys]]` bloklarıyla ya da arayüzden tanımlanır.

```toml
[[hotkeys]]
keys = "ctrl+alt+right"   # modifier'lar: ctrl, alt, shift, win
action = "next"           # next | prev | local | toggle-edges | switch:<makine adı>

[[hotkeys]]
keys = "shift+mouse4"     # fare: middle, mouse4 (x1), mouse5 (x2)
action = "switch:laptop"
```

Tuş adları: `a`-`z`, `0`-`9`, `f1`-`f24`, `left/right/up/down`, `home/end/pageup/pagedown`,
`space`, `tab`, `enter`, `esc`, `ins/del`, `backspace`, `numpad0`-`numpad9` ve noktalama.
Kısayol tetiklenen tuşu yutar; modifier'lar normal çalışır.

## Nasıl çalışır

```
 Host (fiziksel klavye/fare)                      Peer
 ──────────────────────────                       ─────────────────────────
 WH_MOUSE_LL / WH_KEYBOARD_LL ─ kenar / kısayol ─► EnterScreen{edge?, ratio}
 Raw Input (WM_INPUT) dx/dy  ──────────────────► MouseMove ─► SendInput (absolute)
 hook'lar yerel girişi yutar ──────────────────► Key / Button / Wheel ─► SendInput
 imleç gizlenir + ortaya park                     Clipboard / File* ─► pano
 ◄───────────────────────────────────────────────  LeaveScreen{edge, ratio}
 kontrol yerele döner, imleç kenara konur          (veya ReleaseControl ile bırakır)
```

- Tüm mesajlar postcard ile binary kodlanır, u32 uzunluk ön ekiyle çerçevelenir ve
  `secret` doluysa ChaCha20-Poly1305 ile mühürlenir. Anahtarlar HKDF-SHA256 ile her
  bağlantıda rastgele nonce'lardan türetilir; sayaç tabanlı nonce replay'i engeller.
- TCP + `TCP_NODELAY`; art arda gelen fare hareketleri tek çerçevede birleştirilir.
  1 sn heartbeat, 4 sn sessizlikte bağlantı düşmüş sayılır.
- Ana makine uzaktayken sistem imleçleri şeffaf bir imleçle değiştirilir
  (`SetSystemCursor`), çıkışta kullanıcı şeması geri yüklenir (`SPI_SETCURSORS`).
- Enjekte edilen olaylar `dwExtraInfo` etiketi taşır; kendi hook'larımız bunları yutmaz.
- Kontrol başka makineye geçerken basılı kalan tuşlar/butonlar eski makinede bırakılır.

## Bilinen sınırlar

- **Barrier / Synergy / Mouse Without Borders** aynı anda çalışıyorsa kapat; hepsi aynı
  hook'ları kullanır. (Barrier 24800/24801 portlarını tutar; MouseCross bu yüzden 24900 kullanır.)
- Kilit ekranı / güvenli masaüstü (Ctrl+Alt+Del) sırasında giriş iletilemez.
- Yönetici olmadan çalıştırıldığında yönetici pencerelerine ve UAC'ye giriş gitmez.
- Kenar, her monitörün dış kenarıdır. İki monitörün birleştiği çizgi ve L düzenindeki
  çentik (boş köşe) geçiş sayılmaz; kısa monitörün dış kenarı sayılır.
- Alınan dosya ve klasörler `%TEMP%\MouseCross\clipboard\` altında 24 saat tutulur.
  Klasörün içindeki bağlantılar (symlink) gönderilmez.
- Ayar arayüzü yalnızca 127.0.0.1'e bağlanır; kimlik doğrulaması yoktur (yerel kullanıcıya güvenir).

## Proje yapısı

| Dosya | Görev |
|---|---|
| `src/main.rs` | CLI (`run`, `init`, `screen`, `autostart`), loglama, konsol/DPI/yönetici ayarları, restart |
| `src/config.rs` | TOML config, doğrulama, kenar/peer eşlemesi, örnek üretimi |
| `src/hotkey.rs` | Kısayol ayrıştırma ve eşleştirme |
| `src/proto.rs` | Mesajlar (postcard) ve u32 uzunluk ön ekli framing |
| `src/crypto.rs` | PSK → HKDF → ChaCha20-Poly1305 bağlantı mühürleme |
| `src/capture.rs` | Raw Input penceresi, LL hook'lar, kenar tespiti, kısayollar, tray barındırma |
| `src/inject.rs` | `SendInput` ile fare/klavye enjeksiyonu |
| `src/cursor.rs` | İmleç gizleme/gösterme ve konumlandırma |
| `src/screen.rs` | Monitör yerleşimi, dış kenar algılama, kenar/oran hesapları |
| `src/clipboard.rs` | Metin ve dosya (CF_HDROP) pano erişimi |
| `src/transfer.rs` | Dosya ve klasör akışı gönderme/alma durum makinesi |
| `src/net.rs` | TCP dinleme/bağlanma, handshake, heartbeat, coalescing, reconnect |
| `src/sound.rs` | Geçiş sesi (`assets/ping.mp3`) |
| `src/glow.rs` | Kenar ışığı: tıklamayı geçiren, odak çalmayan katmanlı pencere |
| `src/state.rs` | Koordinatör: Local / Remote / Controlled durum makinesi, olay yönlendirme |
| `src/tray.rs` | Tray ikonu ve menü |
| `src/ui.rs` + `assets/ui.html` | Yerel web ayar arayüzü (axum) |
| `assets/logo.svg` | Logo kaynağı; `build.rs` bundan tray ikonu ve exe `.ico` üretir |
| `build.rs` | Windows manifesti, ikon üretimi ve kaynak gömme |

## Lisans

MIT
