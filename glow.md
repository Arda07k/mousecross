Mevcut projemde, Apple'ın yeni iPhone modellerinde Siri etkinleştirildiğinde görülen Siri Edge Glow / Screen Border Glow efektini, monitörler arasında mouse geçişi sırasında tetiklenen bir görsel animasyon olarak uygulamak istiyorum.

İstenen özellik

Mouse Without Borders benzeri mevcut uygulamamda, mouse imleci bir monitörden başka bir monitöre geçtiği anda, hedef monitörün ekran kenarlarında Apple'ın yeni Siri arayüzündeki ışıklı kenar efekti görünsün.

Efekt, Apple'ın Siri tasarımına mümkün olduğunca yakın olmalı. Basit bir border, statik neon çizgisi veya tüm ekranı kaplayan bir overlay istemiyorum.

Görsel tasarım
Ekranın dört kenarı boyunca devam eden, yumuşak ve parlak bir ışık efekti oluştur.
Apple Siri'nin yeni tasarımındaki çok renkli, canlı ve akışkan glow görünümünü referans al.
Mavi, mor, pembe, turuncu ve diğer uyumlu renkler arasında doğal renk geçişleri kullan.
Işıklar statik durmasın; ekran kenarları boyunca akışkan, organik ve yumuşak bir hareket oluştursun.
Ekranın köşelerinde ışıklar doğal biçimde birleşsin.
Kenarlardaki ışığın parlaklığı ve yayılımı gerçekçi bir bloom/glow hissi versin.
Ekranın ortası mümkün olduğunca şeffaf ve görünür kalsın.
Efekt modern, premium, akıcı ve Apple'ın tasarım diline yakın hissettirsin.
Sert kenarlar, pikselli çizgiler, aşırı parlaklık ve rahatsız edici flicker kullanma.
Animasyon davranışı
Mouse mevcut monitörden başka bir monitöre geçtiğinde hedef monitör algılansın.
Mouse geçişi algılandığında Siri tarzı edge glow animasyonu başlasın.
Işıklar kısa bir süre boyunca ekran kenarlarında akarak hareket etsin.
Efekt yumuşak biçimde ortaya çıksın, kısa süre canlı kalsın ve ardından doğal bir fade-out ile kaybolsun.
Mouse hızlı hareket ettiğinde animasyon takılmasın veya titremesin.
Animasyon süresi, parlaklık, renk yoğunluğu ve glow yayılımı gerektiğinde ayarlanabilir olsun.
İsteğe bağlı olarak efekt, ayarlardan etkinleştirilip devre dışı bırakılabilsin.
Teknik gereksinimler
Öncelikle mevcut proje mimarisini, kullanılan framework'ü, programlama dilini ve monitörler arası mouse geçişinin nasıl algılandığını incele.
Mevcut mouse kontrolünü, ekran geçiş mekanizmasını veya diğer temel özellikleri bozma.
Efekti mümkünse ayrı ve yeniden kullanılabilir bir modül veya bileşen olarak geliştir.
Hedef monitörün çözünürlüğünü, konumunu, ölçeklendirmesini ve çoklu monitör düzenini doğru şekilde hesaba kat.
Gerekirse şeffaf, kenarlıksız ve mouse olaylarını engellemeyen bir overlay penceresi kullan.
Overlay, mouse tıklamalarını veya imleç hareketlerini engellememeli; mouse geçiş algılamasına müdahale etmemeli.
Uygulamanın normal kullanımında pencere odağını çalmamalı, görev çubuğunda gereksiz bir pencere oluşturmamalı ve masaüstü etkileşimini bozmamalı.
Animasyon performanslı olmalı; gereksiz CPU/GPU kullanımı, bellek sızıntısı veya arka planda sürekli çalışan pahalı işlemler oluşturmamalı.
Birden fazla monitörde doğru çalışmalı.
Mevcut işletim sistemi ve framework'ün sunduğu en uygun teknikleri kullan. Gereksiz bağımlılık ekleme.
Uygulama yaklaşımı

Önce mevcut kod tabanını incele ve en doğru entegrasyon noktasını belirle. Ardından efekti mevcut mimariye uygun biçimde uygula.

Efektin görsel kalitesi için uygun bir shader, canvas, GPU hızlandırmalı animasyon veya framework'ün desteklediği eşdeğer bir yöntem kullanabilirsin. Teknolojiyi mevcut projeyi incelemeden varsayma.

Apple'ın orijinal Siri efektinin kaynak koduna veya özel varlıklarına erişimin olduğunu varsayma. Görsel davranışı ve estetiği, mevcut teknolojilerle mümkün olduğunca yakın biçimde yeniden oluştur.

İlk olarak çalışan bir MVP geliştir. Ardından animasyonun zamanlamasını, renk geçişlerini, glow yoğunluğunu ve ekran kenarlarına uyumunu iyileştir.

Kabul kriterleri
Mouse başka bir monitöre geçtiğinde efekt doğru ekranda tetikleniyor.
Dört ekran kenarında tutarlı, akışkan ve çok renkli bir glow oluşuyor.
Efekt, Apple'ın yeni Siri ekran kenarı animasyonunu güçlü biçimde andırıyor.
Mouse hareketi, tıklamalar ve monitörler arası geçişler normal şekilde çalışmaya devam ediyor.
Animasyon monitör çözünürlükleri ve ölçeklendirmeleri değiştiğinde bozulmuyor.
Efekt kapatılabiliyor ve uygulamanın performansını olumsuz etkilemiyor.

Önemli: Sadece bir tasarım önerisi veya örnek kod üretme. Mevcut projeyi incele, gerekli kod değişikliklerini gerçekleştir, entegrasyonu tamamla ve çalışmasını doğrula. Mevcut özellikleri koru. Mimari bir engel varsa bunu açıkla ve en uygun alternatifi uygula.