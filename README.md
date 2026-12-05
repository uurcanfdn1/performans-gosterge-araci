# Performans

Windows 10 ve 11 için Rust ile geliştirilmiş hafif performans izleme paneli. CPU, GPU, RAM, VRAM ve FPS bilgilerini tek pencerede gösterir.

## v0.2.6 — bağımsız uygulama adı

Kurulum, Windows Başlat menüsü ve görev yöneticisinde uygulamanın görünen adı yalnızca **Performans** olarak korunur. Mevcut ayarlar ile kurulum kimliği değişmez.

## v0.2.4 — güncel donanım ölçümleri

- AMD ADL ve Intel IGCL sürücü arayüzleri bulunan sistemlerde GPU sıcaklığı ve saat hızı için ek okuma yolları.
- CPU fiziksel çekirdek sıcaklıkları, işlemci paket sıcaklığı ve ACPI termal bölgesi ölçümleri için ayrı gösterim.
- NVIDIA NVML, Windows PDH ve desteklenen donanım sensörlerinden gelen veriler korunur; erişilemeyen ölçümler uydurulmaz.
- Kurulum sihirbazı, eski sürümün kişisel ayarlarını koruyacak şekilde aynı uygulama klasörüne kurulum yapar.

## Özellikler

- CPU, GPU ve bellek kullanımı için ayrı paneller
- Desteklenen sensörlerde sıcaklık ve donanım bilgileri
- Oyunlar için ekran üstü (OSD) performans göstergesi
- Renkler, saydamlık, yazı boyutu ve arka plan görseli ayarları
- Pencereyi üstte tutma ve sistem tepsisinde çalışma
- Kullanıcı tercihlerini yerel olarak kaydetme

Bazı metrikler donanıma ve Windows erişim izinlerine bağlıdır. Desteklenmeyen veya erişilemeyen değerler gösterilmeyebilir.

## Kullanım

[Releases](https://github.com/uurcanfdn1/performans-gosterge-araci/releases) bölümünden **Performans-Setup.exe** kurulum dosyasını indirin. Kurulumsuz kullanım için **Performans.exe** seçeneği de bulunur.

Uygulamayı açtıktan sonra sol taraftan ölçüm panelini seçebilir, sağ üstteki ayarlardan görünümü değiştirebilirsiniz. Raptiye düğmesi pencereyi üstte tutar; X düğmesi uygulamayı sistem tepsisine gizler. OSD ayarları için gamepad simgesini kullanın.

Performans izleme ve FPS ölçümü için Windows yönetici izni isteyebilir.

## Kaynak düzeni ve Windows derleme

- `src/`: uygulama, ölçümler, OSD, FPS ve sistem tepsisi kodu
- `assets/`: simgeler ve simge üretme aracı
- `installer/`: Inno Setup kurulum tanımı
- `.github/workflows/`: Windows testleri, derleme, kurulum/kaldırma denemesi ve GitHub Release yayını
- `target/` ve `dist/`: yerel derleme çıktıları (GitHub kaynak kodundan hariç)

Windows x64 üzerinde Rust MSVC araç zinciri ile `cargo test --locked` ve `cargo build --release --locked` çalıştırılabilir. Release dosyaları GitHub Actions tarafından üretilir; indirmelerin SHA-256 özetleri `SHA256SUMS.txt` dosyasındadır.
