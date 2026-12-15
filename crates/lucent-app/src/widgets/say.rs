//! Commands said in plain words, in Lucent's 16 languages and with spelling mistakes: « monte un peu le son »,
//! « etein le blutooth », « make the screen brighter », « 音量を上げて ». Pure: text in, `Say` rows out; no network, no AI.
//!
//! Each word becomes a concept (`W`) through `VOC`, the closest spelling winning (`near`); a few set phrases come
//! first. A command is then a combination of concepts, so the order of the words does not matter. Words nobody knows
//! count against it: « dark souls » is not dark mode.

use std::cell::RefCell;
use std::sync::OnceLock;

use lucent_core::i18n::{Lang, Text, bi, tr, ui};
use lucent_core::win32::app_search::{fold, near};
use lucent_core::win32::media_smtc::MediaCommand;
use lucent_core::win32::power::PowerAction;

use super::Act;
use super::answer::Tweak;

#[derive(Clone, Debug, PartialEq)]
pub struct Say {
    pub title: String,
    pub act: Act,
    /// Runs on the second Enter only.
    pub confirm: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum W {
    // Verbs and degrees
    Up, Down, More, Less, On, Off, Open, Close, Show, Hide, Search, Set, Next, Prev, Pause, Play, Max, Min, Half, New, Clean, Not,
    Big, Small,
    // Things
    Sound, Mute, Unmute, Bright, Screen, Dark, Light, Mode, Wifi, Bluetooth, Hotspot, Mic, Music, Pc, Session, Lock, Sleep, Restart,
    Shutdown, Desktop, Ram, Saver, Dnd, Dock, Colour, Theme, Lyrics, Bulge, Game, Shot, TaskMgr, Settings, Clipboard, Folder,
    Downloads, Documents, Pictures, Trash,
    /// Small words that carry nothing here.
    Filler,
}
use W::*;

/// Every spelling of a concept, all languages together (fr en es de it pt nl tr ru ar fa ja ko zh).
const VOC: &[(W, &str)] = &[
    (Up, "monte monter montes augmente augmenter augmentes hausse hausser eleve elever remonte remonter fort forte haut haute raise increase higher loud louder up boost turnup sube subir subi aumenta aumentar alto alta fuerte lauter erhohe erhohen hoch hoher alza alzare aumentare aumente suba mais\u{200B} harder hoger omhoog verhoog verhogen artir yukselt ac\u{200B} yuksek прибавь прибавить увеличь увеличить громче повысь выше подними ارفع زد زيد اعلى بیشتر زیاد ببر بالا 上げ 大きく 明るく 올려 높여 키워 크게 调高 增大 增加 提高 大声 调大 加大"),
    (Down, "baisse baisser baisses diminue diminuer diminues reduis reduire descend descends descendre bas basse doucement lower decrease reduce quieter softer down baja bajar bajo reduce reducir disminuye disminuir leiser senke senken verringere verringern runter niedriger abbassa abbassare basso riduci ridurre diminuisci abaixa abaixar baixa baixar diminua diminuir reduzir zachter lager omlaag verlaag verlagen azalt dusur kis\u{200B} alcalt убавь убавить уменьши уменьшить тише понизь ниже опусти اخفض خفض قلل اقل کم کاهش پایین 下げ 小さく 暗く 내려 낮춰 줄여 작게 调低 减小 减少 降低 小声 调小"),
    (More, "plus more mas mehr piu mais meer daha больше более اكثر もっと 더 更"),
    (Less, "moins less menos weniger meno minder az меньше менее 덜"),
    (On, "connecte connecter connect conecta conectar verbinde verbinden collega verbind active activer actives allume allumer allumes rallume reactive reactiver remets remet demarre\u{200B} enable on activate switchon activa activar enciende encender prende an einschalten aktiviere aktivieren anschalten accendi accendere attiva attivare ativa ativar ligar liga ligue aan inschakelen aanzetten activeer ac etkinlestir baslat\u{200B} включи включить вкл активируй شغل تشغيل فعل روشن فعال オン つけ 有効 켜 켜줘 활성화 打开 开启 启用"),
    (Off, "deconnecte deconnecter disconnect desconecta desconectar trennen scollega desactive desactiver desactives eteins eteint eteind eteindre etein coupe couper coupes arrete arreter stop stoppe enleve enlever retire vire off disable deactivate turnoff desactiva desactivar apaga apagar quita quitar para aus ausschalten deaktiviere deaktivieren abschalten spegni spegnere disattiva disattivare ferma desativa desativar desliga desligar desligue uit uitschakelen uitzetten deactiveer kapat devre kapa выключи выключить выкл отключи отключить убери اطفئ اطفي اغلق ايقاف اوقف عطل خاموش قطع オフ 消し 消す 消して 切って 無効 꺼 꺼줘 끄기 비활성화 关闭 关掉 停用 关"),
    (Open, "ouvre ouvrir ouvres ouvrez lance lancer lances demarre demarrer execute open launch run start abre abrir lanza lanzar inicia iniciar ejecuta offne offnen starte starten apri aprire avvia avviare abra abrir executa openen baslat calistir ac открой открыть запусти запустить افتح شغل بازکن اجرا 開いて 開く 起動 열어 열어줘 실행 打开 启动 运行"),
    (Close, "ferme fermer close cierra cerrar schliesse schliessen chiudi chiudere fecha fechar sluit sluiten закрой закрыть بستن 閉じ 닫아 关闭"),
    (Show, "montre montrer affiche afficher show display\u{200B} muestra mostrar zeig zeige zeigen mostra mostrare toon tonen goster покажи показать اظهر نمایش 表示 보여 显示"),
    (Hide, "cache cacher masque masquer hide oculta ocultar esconde esconder verstecke verstecken ausblenden nascondi nascondere verberg verbergen gizle sakla спрячь скрой скрыть اخف اخفي پنهان 隠し 숨겨 隐藏"),
    (Search, "cherche chercher cherches recherche rechercher trouve trouver search find google googler look busca buscar encuentra suche suchen such finde cerca cercare trova procura procurar pesquisa pesquisar zoek zoeken ara bul найди найти поищи искать ابحث بحث جستجو 検索 探して 검색 찾아 搜索 搜 查找"),
    (Set, "mets met mettre mettez passe\u{200B} regle regler change changer rends set make put turn switch pon poner pone cambia cambiar stell stelle stellen setze setzen mach machen andere metti mettere imposta coloca colocar muda mudar defina zet zetten maak verander yap ayarla degistir поставь сделай установи измени переключи اجعل ضع غير تنظیم بذار 設定して 変えて 바꿔 설정해 设为 设置为 换成"),
    (Next, "suivant suivante suivants prochain prochaine passe passer saute sauter next skip siguiente proximo proxima salta nachste nachster nachstes weiter uberspringe prossimo prossima successivo avanti pular pule volgende overslaan sonraki gec atla следующий следующая следующую дальше пропусти التالي التاليه تخطي بعدی 次 飛ばして 다음 넘겨 下一 下一首 下一个 跳过"),
    (Prev, "precedent precedente retour avant previous back last anterior vorherige vorheriger vorheriges zuruck precedente indietro voltar vorige terug onceki geri предыдущий предыдущая предыдущую назад السابق السابقه قبلی 前の 戻して 이전 上一 上一首 上一个"),
    (Pause, "pause pauser pausa pausar pausiere pausieren pauzeer pauze duraklat durdur пауза паузу приостанови توقف مکث 一時停止 止めて 일시정지 멈춰 暂停"),
    (Play, "joue jouer lis lire lecture lance reprends reprendre play resume reproduce reproducir reanuda abspielen spiel spiele fortsetzen riproduci suona riprendi tocar toca toque reproduzir retomar speel afspelen hervat oynat cal devam включи играй воспроизведи продолжи شغل پخش 再生 流して 재생 틀어 播放 放"),
    (Max, "max maxi maximum maximal maximale fond maximo massimo maximaal maksimum azami максимум полную اقصى حداکثر 最大 최대 full"),
    (Min, "zero cero null ноль min mini minimum minimal minimale minimo minimaal asgari минимум ادنى حداقل 最小 최소"),
    (Half, "moitie half mitad halfte meta\u{200B} metade meta helft yari половина половину نصف نیمه 半分 절반 一半"),
    (New, "nouveau nouvelle nouvel new cree creer create nuevo nueva crea crear neuer neuen neues neue nuovo nuova novo nova criar nieuw nieuwe yeni olustur новый создай جديد جدید 新しい 새 새로운 新建 新"),
    (Clean, "nettoie nettoyer vide vider libere liberer efface effacer clean clear free flush purge limpia limpiar vacia vaciar libera liberar borra leeren leere bereinige freigeben pulisci pulire svuota limpa limpar esvazia maak\u{200B} leeg opschonen wissen temizle bosalt очисти очистить освободи نظف امسح پاک 掃除 クリア 정리 비워 清理 清空 释放"),
    (Not, "pas jamais empeche don dont never nicht niemals niet nooit asla нельзя لا"),
    (Big, "grand grande gros grosse agrandis agrandir big bigger large larger grosser grande agranda agrandar grosse vergrossere grosses ingrandisci grosso aumentada groot groter vergroot buyuk buyut большой больше увеличь كبير كبر بزرگ 大きい 큰 大"),
    (Small, "petit petite reduis retrecis small smaller tiny pequeno pequena chico klein kleiner verkleinere piccolo piccola rimpicciolisci kleiner verklein kucuk kucult маленький меньше صغير صغر کوچک 小さい 작은 小"),
    (Sound, "bruit noise ruido larm rumore son sons volume sound audio sonido volumen ton lautstarke klang suono audio som geluid ses sesi sesini звук громкость звука الصوت صوت صدا صدای 音量 音 소리 볼륨 음량 声音 音量"),
    (Mute, "mute muet mutes silence silencieux sourdine silent silencio silenciar stumm stummschalten silenzio silenzia muto mudo silenciar dempen stil sessiz sustur беззвучный заглуши صامت اكتم بیصدا ミュート 消音 음소거 静音"),
    (Unmute, "unmute demute demuter"),
    (Bright, "luminosite lumiere clarte brightness bright brighter dim dimmer\u{200B} brillo luminosidad helligkeit heller luminosita brilho luminosidade helderheid parlaklik parlakligi parlakligini яркость ярче سطوع الاضاءه روشنایی 明るさ 輝度 밝기 亮度"),
    (Screen, "ecran ecrans moniteur screen display monitor pantalla bildschirm schermo tela scherm beeldscherm ekran ekrani экран экрана монитор شاشه الشاشه صفحه 画面 화면 屏幕"),
    (Dark, "sombre noir\u{200B} fonce nuit dark darker night oscuro oscura dunkel dunkler dunkle nacht scuro scura buio escuro escura donker donkere karanlik koyu темный темная темную темнее ночной داكن مظلم ليلي تاریک تیره ダーク 暗い 어두운 다크 深色 暗色 黑暗 夜间"),
    (Light, "clair claire jour light lighter day claro clara hell helle heller chiaro chiara licht lichte aydinlik acik светлый светлая светлую светлее дневной فاتح نهاري ライト 明るい 밝은 라이트 浅色 亮色"),
    (Mode, "mode modo modus modalita modu режим وضع حالت モード 모드 模式"),
    (Wifi, "wifi wlan internet reseau network red\u{200B} rede rete netzwerk netwerk вайфай интернет وايفاي واي وای 와이파이 无线 无线网"),
    (Bluetooth, "bluetooth bluethooth blutooth bluetoot блютуз بلوتوث ブルートゥース 블루투스 蓝牙"),
    (Hotspot, "hotspot partage tethering точка هوتسبوت テザリング 핫스팟 热点"),
    (Mic, "micro microphone mic microfono mikrofon mikro microfone microfoon микрофон ميكروفون مايك میکروفون マイク 마이크 麦克风 麦"),
    (Music, "musique musiques muzik musik zik chanson chansons morceau titre piste son\u{200B} music song songs track tune musica cancion tema lied lieder titel canzone brano faixa muziek nummer liedje sarki sarkiyi parca muzigi музыка музыку песня песню трек موسيقى الموسيقى اغنيه الاغنيه موسیقی اهنگ 音楽 曲 음악 노래 音乐 歌 歌曲"),
    (Pc, "pc ordi ordinateur machine windows computer laptop ordenador computadora equipo rechner portatile computador portatil bilgisayar bilgisayari компьютер комп ноутбук الكمبيوتر كمبيوتر الحاسوب جهاز الجهاز کامپیوتر رایانه パソコン コンピューター 컴퓨터 电脑 计算机"),
    (Session, "session sesion sitzung sessione sessao sessie oturum сеанс"),
    (Lock, "verrouille verrouiller verouille verouiller verrouillage bloque bloquer lock bloquea bloquear sperre sperren blocca bloccare bloqueia bloquear vergrendel vergrendelen kilitle заблокируй блокировка заблокировать اقفل قفل ロック 잠가 잠금 锁定 锁屏"),
    (Sleep, "veille dors dormir endors sleep suspend hibernate suspende suspender dormir schlafen schlafmodus energiesparmodus ruhezustand sospendi sospensione suspender dormi slaap slaapstand uyku uyut сон спящий усыпи سكون نوم خواب スリープ 절전 잠자기 睡眠 休眠"),
    (Restart, "redemarre redemarrer redemarrage relance restart reboot reinicia reiniciar neustart neustarten riavvia riavviare reiniciar reinicie herstart herstarten opnieuw yenidenbaslat перезагрузи перезагрузить перезапусти перезагрузка إعادة\u{200B} ريستارت ریستارت 再起動 재시작 다시시작 重启 重新启动"),
    (Shutdown, "eteins eteint eteind eteindre etein shutdown poweroff apaga apagar herunterfahren ausschalten spegni spegnere arresta desliga desligar afsluiten uitschakelen kapat выключи выключить اطفئ خاموش シャットダウン 電源を切 종료 关机"),
    (Desktop, "bureau bureaux desktop desktops escritorio schreibtisch scrivania bureaublad masaustu стол рабочий المكتب دسکتاپ デスクトップ 바탕화면 데스크톱 桌面"),
    (Ram, "ram memoire memory memoria speicher arbeitsspeicher geheugen bellek bellegi память оперативка الذاكره ذاكره حافظه メモリ 메모리 内存"),
    (Saver, "economiseur economie saver battery batterie bateria akku energiesparen batteria risparmio economia accu besparing pil tasarruf батарея энергосбережение البطاريه باتری 省電力 バッテリー 배터리 省电 电池"),
    (Dnd, "dnd concentration focus noperturbar konzentration beklenti 集中 방해금지 勿扰 专注"),
    (Dock, "dock barre barres bar taskbar lucent barra leiste taskleiste balk taakbalk cubuk cubugu панель панели док شريط الشريط نوار ドック バー 독 작업표시줄 任务栏 程序坞"),
    (Colour, "couleur couleurs accent color colour colores farbe akzent colore cor cores kleur renk rengi цвет لون رنگ 色 색 색상 颜色"),
    (Theme, "theme themes tema thema тему тема السمه پوسته テーマ 테마 主题"),
    (Lyrics, "paroles parole lyrics letra letras liedtext songtext testo testi songteksten sozleri текст كلمات متن 歌詞 가사 歌词"),
    (Bulge, "bulle bulles bulge bubble bubbles visualiseur visualizer burbuja blase bolla bolha bubbel balon пузырь فقاعه バブル 버블 气泡"),
    (Game, "jeu jeux gaming gamer game juego juegos spiel gioco giochi jogo jogos spel oyun игра игровой العاب لعب بازی ゲーム 게임 游戏"),
    (Shot, "capture screenshot screenshots captura bildschirmfoto screenshotten schermafbeelding schermata скриншот لقطه اسکرینشات スクリーンショット スクショ 스크린샷 캡처 截图 截屏"),
    (TaskMgr, "taskmanager taskmgr gorevyoneticisi タスクマネージャー 작업관리자 任务管理器"),
    (Settings, "parametre parametres reglage reglages option options settings setting preferences ajustes configuracion einstellung einstellungen impostazioni configuracoes ajuste instellingen ayarlar ayarlari настройки настройка الاعدادات اعدادات تنظیمات 設定 설정 设置"),
    (Clipboard, "pressepapier pressepapiers clipboard portapapeles zwischenablage appunti klembord pano буфер الحافظه کلیپبورد クリップボード 클립보드 剪贴板"),
    (Folder, "dossier dossiers fichiers folder directory carpeta ordner cartella pasta map klasor klasoru папка папку مجلد پوشه フォルダ 폴더 文件夹"),
    (Downloads, "telechargement telechargements telecharger downloads download descargas heruntergeladen scaricati transferencias indirilenler загрузки التنزيلات دانلودها ダウンロード 다운로드 下载"),
    (Documents, "documents document documentos dokumente documenti documenten belgeler документы المستندات اسناد ドキュメント 문서 文档"),
    (Pictures, "images image photos photo pictures picture imagenes fotos bilder immagini imagens afbeeldingen resimler фото картинки الصور تصاویر 写真 画像 사진 图片 照片"),
    (Trash, "corbeille poubelle trash bin papelera papierkorb cestino lixeira prullenbak coptu корзина корзину سله زباله ゴミ箱 휴지통 回收站"),
    (Filler, "jveux veut le la les un une des de du d l s t au aux a et en sur dans moi mon ma mes ton ta tes ce cet cette ca c est il elle je tu j y peu peux pourrais peut veux voudrais stp svp plait plaît merci maintenant vite tout toute tres trop bien faire fais fait faut donc alors \
        prends prendre capturer vas va aller take get give go toma haz saca nimm gib prendi fai tira neem doe \n        the an to of in at it me my your this that is be i you can could would want please pls now just little bit really too very all and by for from app application programme program logiciel fichier file hey lucent\u{200B} ok \
        el los las al del por favor mi un poco quiero puedes ahora der die das den dem ein eine einen bitte mal auf zu zum mir mein meine ist etwas kannst du ich jetzt il lo gli i per favore puoi adesso po o os as no na um uma meu minha pode agora het een aub alsjeblieft mijn kun je nu naar op \
        lutfen bana bir biraz beni simdi пожалуйста мне мой на до в и чуть немного сейчас من في على الى لي من فضلك رجاء لطفا را رو کن به を して ください 해줘 좀 을 를 请 把 一下 吧"),
];

/// Set phrases, word by word (spelling mistakes allowed in each), and what they mean.
const PHRASES: &[(&str, &[W])] = &[
    ("trop fort", &[Sound, Down]), ("trop bruyant", &[Sound, Down]), ("too loud", &[Sound, Down]), ("demasiado alto", &[Sound, Down]), ("muy fuerte", &[Sound, Down]), ("zu laut", &[Sound, Down]), ("troppo alto", &[Sound, Down]), ("muito alto", &[Sound, Down]), ("te hard", &[Sound, Down]), ("cok yuksek", &[Sound, Down]), ("слишком громко", &[Sound, Down]),
    ("pas de son", &[Sound, Mute]), ("plus de son", &[Sound, Up]), ("no sound", &[Sound, Mute]), ("change de musique", &[Music, Next]), ("change la musique", &[Music, Next]), ("change de chanson", &[Music, Next]), ("change the song", &[Music, Next]), ("change the music", &[Music, Next]), ("cambia la musica", &[Music, Next]),
    ("moins fort", &[Sound, Down]), ("plus doucement", &[Sound, Down]), ("turn it down", &[Sound, Down]), ("quieter", &[Sound, Down]), ("leiser", &[Sound, Down]), ("тише", &[Sound, Down]),
    ("entends rien", &[Sound, Up]), ("entends pas", &[Sound, Up]), ("plus fort", &[Sound, Up]), ("turn it up", &[Sound, Up]), ("louder", &[Sound, Up]), ("can t hear", &[Sound, Up]), ("too quiet", &[Sound, Up]), ("mas fuerte", &[Sound, Up]), ("no oigo", &[Sound, Up]), ("lauter", &[Sound, Up]), ("zu leise", &[Sound, Up]), ("piu forte", &[Sound, Up]), ("mais alto", &[Sound, Up]), ("harder", &[Sound, Up]), ("громче", &[Sound, Up]),
    ("trop sombre", &[Bright, Up]), ("vois rien", &[Bright, Up]), ("too dark", &[Bright, Up]), ("zu dunkel", &[Bright, Up]), ("muy oscuro", &[Bright, Up]), ("troppo scuro", &[Bright, Up]), ("muito escuro", &[Bright, Up]), ("brighter", &[Bright, Up]), ("heller", &[Bright, Up]), ("ярче", &[Bright, Up]),
    ("trop lumineux", &[Bright, Down]), ("trop clair", &[Bright, Down]), ("mal aux yeux", &[Bright, Down]), ("too bright", &[Bright, Down]), ("zu hell", &[Bright, Down]), ("muy brillante", &[Bright, Down]), ("dim", &[Bright, Down]), ("dimmer", &[Bright, Down]),
    ("ne pas deranger", &[Dnd]), ("pas deranger", &[Dnd]), ("do not disturb", &[Dnd]), ("don t disturb", &[Dnd]), ("no molestar", &[Dnd]), ("nicht storen", &[Dnd]), ("non disturbare", &[Dnd]), ("nao perturbe", &[Dnd]), ("niet storen", &[Dnd]), ("rahatsiz etme", &[Dnd]), ("не беспокоить", &[Dnd]), ("عدم الازعاج", &[Dnd]), ("مزاحم نشوید", &[Dnd]),
    ("gestionnaire des taches", &[TaskMgr]), ("gestionnaire de taches", &[TaskMgr]), ("gestionnaire taches", &[TaskMgr]), ("task manager", &[TaskMgr]), ("administrador de tareas", &[TaskMgr]), ("gestione attivita", &[TaskMgr]), ("gerenciador de tarefas", &[TaskMgr]), ("gorev yoneticisi", &[TaskMgr]), ("диспетчер задач", &[TaskMgr]), ("مدير المهام", &[TaskMgr]),
    ("presse papier", &[Clipboard]), ("presse papiers", &[Clipboard]), ("буфер обмена", &[Clipboard]),
    ("wi fi", &[Wifi]), ("واي فاي", &[Wifi]), ("وای فای", &[Wifi]),
    ("shut down", &[Shutdown]), ("power off", &[Shutdown]), ("shut off", &[Off, Shutdown]), ("fahr herunter", &[Shutdown]), ("ايقاف التشغيل", &[Shutdown]),
    ("yeniden baslat", &[Restart]), ("اعاده التشغيل", &[Restart]), ("اعاده تشغيل", &[Restart]), ("راه اندازی مجدد", &[Restart]), ("start neu", &[Restart]), ("starte neu", &[Restart]), ("neu starten", &[Restart]),
    ("a fond", &[Max]), ("al massimo", &[Max]), ("au max", &[Max]),
    ("barre des taches", &[Dock]), ("barre de taches", &[Dock]), ("task bar", &[Dock]), ("gorev cubugu", &[Dock]),
    ("panneau de configuration", &[]), ("control panel", &[]),
];

const COLOURS: &[(&str, &str)] = &[
    ("#FF5FA2", "rose pink rosa pembe розовый وردي صورتی ピンク 분홍 粉色"),
    ("#FF453A", "rouge red rojo rojo rot rosso vermelho rood kirmizi красный احمر قرمز 赤 빨간 빨강 红色"),
    ("#FF9F0A", "orange naranja arancione laranja oranje turuncu оранжевый برتقالي نارنجی オレンジ 주황 橙色"),
    ("#FFD60A", "jaune yellow amarillo gelb giallo amarelo geel sari желтый اصفر زرد 黄色 노란 노랑"),
    ("#30D158", "vert verte green verde grun groen yesil зеленый اخضر سبز 緑 초록 绿色"),
    ("#40C8E0", "turquoise teal cyan turquesa turkis turchese turkuaz бирюзовый"),
    ("#0A84FF", "bleu bleue blue azul blau blu blauw mavi синий ازرق ابی 青 파란 파랑 蓝色"),
    ("#BF5AF2", "violet violette purple morado lila viola roxo paars mor фиолетовый بنفسجي بنفش 紫 보라 紫色"),
    ("#8E8E93", "gris grise grey gray grau grigio cinza grijs gri серый رمادي خاکستری 灰色 회색"),
    ("#F2F2F7", "blanc blanche white blanco weiss bianco branco wit beyaz белый ابيض سفید 白 흰 白色"),
];

/// Lowercase, no accents, one spelling per letter (ı = i, ё = е, أ = ا, Persian ی / ک = Arabic ones).
fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in fold(s).chars() {
        match c {
            'ı' => out.push('i'),
            'ş' => out.push('s'),
            'ğ' => out.push('g'),
            'ß' => out.push_str("ss"),
            'œ' => out.push_str("oe"),
            'ё' => out.push('е'),
            'أ' | 'إ' | 'آ' => out.push('ا'),
            'ة' => out.push('ه'),
            'ى' | 'ی' => out.push('ي'),
            'ک' => out.push('ك'),
            // Combining marks, Arabic vowels, joiners (and the U+200B that switches a word of `VOC` off).
            '\u{0300}'..='\u{036F}' | '\u{064B}'..='\u{0652}' | '\u{200C}' | '\u{200D}' => {}
            c => out.push(c),
        }
    }
    out
}

/// Scripts written without spaces (or, for Korean, with particles glued on): words are looked for inside the text.
fn glued(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}')
}

struct Vocab {
    /// Spaced scripts.
    words: Vec<(W, String)>,
    /// Glued scripts, longest first.
    inside: Vec<(W, String)>,
    phrases: Vec<(Vec<String>, &'static [W])>,
}

fn vocab() -> &'static Vocab {
    static V: OnceLock<Vocab> = OnceLock::new();
    V.get_or_init(|| {
        let all = VOC.iter().flat_map(|(w, l)| l.split_whitespace().filter(|s| !s.contains('\u{200B}')).map(|s| (*w, norm(s))));
        let (mut inside, words): (Vec<_>, Vec<_>) = all.partition(|(_, s)| s.chars().any(glued));
        inside.sort_by_key(|(_, s)| std::cmp::Reverse(s.chars().count()));
        let mut phrases: Vec<(Vec<String>, _)> = PHRASES.iter().map(|(p, w)| (p.split_whitespace().map(norm).collect(), *w)).collect();
        // « too bright » before « bright ».
        phrases.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        Vocab { words, inside, phrases }
    })
}

fn tokens(q: &str) -> Vec<String> {
    norm(q).split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(String::from).collect()
}

/// How far a typed word is from a known one; the last word may still be half typed.
fn distance(typed: &str, known: &str, last: bool) -> Option<usize> {
    near(typed, known).or_else(|| (last && typed.chars().count() >= 4 && known.starts_with(typed)).then_some(1))
}

/// Every concept of the closest spelling (« lance » opens and plays).
fn concepts(t: &str, last: bool) -> Vec<W> {
    let mut best = usize::MAX;
    let mut out = Vec::new();
    // Arabic article.
    let bare = t.strip_prefix("ال").filter(|b| b.chars().count() >= 3);
    for (w, s) in &vocab().words {
        let Some(d) = [Some(t), bare].into_iter().flatten().filter_map(|t| distance(t, s, last)).min() else { continue };
        if d < best {
            best = d;
            out.clear();
        }
        if d == best && !out.contains(w) {
            out.push(*w);
        }
    }
    out
}

#[derive(Default)]
struct Said {
    has: Vec<W>,
    colour: Option<&'static str>,
    /// A number, and whether it is a step (« de 10 », « by 10 »: true) or a level (« à 50 »: false), if said.
    number: Option<(i32, Option<bool>)>,
    unknown: usize,
}

impl Said {
    fn is(&self, w: W) -> bool {
        self.has.contains(&w)
    }
    fn any(&self, w: &[W]) -> bool {
        w.iter().any(|w| self.is(*w))
    }
    /// Nothing else than these was said.
    fn only(&self, w: &[W]) -> bool {
        self.has.iter().all(|h| w.contains(h))
    }
    fn on_off(&self) -> Option<bool> {
        if self.any(&[Off, Close, Hide]) {
            Some(false)
        } else {
            self.any(&[On, Show, Set]).then_some(true)
        }
    }
    /// +1 louder / brighter, -1 the other way. « plus bas » is down, « moins fort » too.
    fn way(&self) -> Option<i32> {
        if self.any(&[Less, Down]) {
            Some(-1)
        } else {
            self.any(&[Up, More]).then_some(1)
        }
    }
    /// (percent, is a step).
    fn level(&self) -> Option<(i32, bool)> {
        let way = self.way();
        match (self.number, way) {
            (Some((n, step)), Some(w)) if step.unwrap_or(n <= 20) => Some((w * n.min(100), true)),
            (Some((n, _)), _) => Some((n.min(100), false)),
            _ if self.is(Max) => Some((100, false)),
            _ if self.is(Half) => Some((50, false)),
            _ if self.is(Min) => Some((0, false)),
            (None, Some(w)) => Some((w * 10, true)),
            _ => None,
        }
    }
}

fn parse(q: &str) -> Said {
    let v = vocab();
    let mut s = Said::default();
    let add = |s: &mut Said, w: W| {
        if w != Filler && !s.has.contains(&w) {
            s.has.push(w);
        }
    };
    // Japanese, Chinese, Korean: take the known words out of the text, longest first.
    let mut text = norm(q);
    let glued_text = text.chars().any(glued);
    if glued_text {
        for (hex, names) in COLOURS {
            if names.split_whitespace().any(|n| n.chars().any(glued) && text.contains(n)) {
                s.colour = Some(hex);
            }
        }
        let mut from = 0;
        while from < v.inside.len() {
            let word = &v.inside[from].1;
            let n = v.inside[from..].iter().take_while(|(_, w)| w == word).count();
            if text.contains(word.as_str()) {
                // The same word may stand for several concepts, listed apart.
                for (w, x) in &v.inside {
                    if x == word {
                        add(&mut s, *w);
                    }
                }
                text = text.replace(word.as_str(), " ");
            }
            from += n;
        }
        text.retain(|c| !glued(c));
    }
    let mut t: Vec<Option<String>> = tokens(&text).into_iter().map(Some).collect();
    for (p, w) in &v.phrases {
        if t.len() < p.len() {
            continue;
        }
        // A one-word phrase must be spelt right: its neighbours are in `VOC`.
        let exact_only = p.len() == 1;
        for i in 0..=t.len() - p.len() {
            if p.iter().zip(&t[i..]).all(|(p, t)| t.as_deref().is_some_and(|t| t == p || (!exact_only && near(t, p).is_some()))) {
                t[i..i + p.len()].fill(None);
                w.iter().for_each(|w| add(&mut s, *w));
                if w.is_empty() {
                    s.unknown += 9;
                }
            }
        }
    }
    let n = t.len();
    for i in 0..n {
        let Some(w) = t[i].as_deref() else { continue };
        if let Ok(x) = w.parse::<i32>() {
            let step = i.checked_sub(1).and_then(|j| t[j].as_deref()).and_then(|b| match b {
                "de" | "by" | "um" | "di" | "por" | "на" | "met" | "ب" => Some(true),
                "a" | "to" | "at" | "auf" | "al" | "para" | "ate" | "до" | "naar" | "op" | "الى" => Some(false),
                _ => None,
            });
            s.number = Some((x.max(0), step));
            continue;
        }
        let found = concepts(w, i + 1 == n);
        let hue = COLOURS.iter().find(|(_, names)| names.split_whitespace().any(|c| near(w, &norm(c)) == Some(0) || (found.is_empty() && near(w, &norm(c)).is_some())));
        if let Some((hex, _)) = hue {
            s.colour = Some(hex);
        } else if found.is_empty() {
            s.unknown += usize::from(w.chars().count() > 1);
        }
        found.into_iter().for_each(|w| add(&mut s, w));
    }
    s
}

/// The rows for a query: its commands, then a web search it asks for. The menus ask on every frame: the last answer is
/// kept.
pub fn rows(q: &str, lang: Lang) -> Vec<Say> {
    thread_local!(static LAST: RefCell<(String, Lang, Vec<Say>)> = const { RefCell::new((String::new(), Lang::Fr, Vec::new())) });
    LAST.with_borrow_mut(|last| {
        if last.0 != q || last.1 != lang {
            *last = (q.to_string(), lang, says(q, lang).into_iter().chain(web(q, lang)).collect());
        }
        last.2.clone()
    })
}

/// The commands the text says (none most of the time: an app or file name).
fn says(q: &str, lang: Lang) -> Vec<Say> {
    let s = parse(q);
    // « n'éteins pas le PC » does nothing. A lone known word must be the whole query; two allow two unknown words.
    if s.has.is_empty() || s.is(Not) || s.unknown > if s.has.len() >= 2 { 2 } else { 0 } {
        return Vec::new();
    }
    let l = |f: &'static str, e: &'static str| bi(lang, f, e).to_string();
    let k = |key: &'static str| ui(lang, key).to_string();
    let colon = if lang == Lang::Fr { " : " } else { ": " };
    let one = |title: String, act: Act| vec![Say { title, act, confirm: false }];
    let state = |on: bool| ui(lang, if on { "sysmenu.on" } else { "sysmenu.off" });
    let flag = |label: &str, act: &dyn Fn(bool) -> Act| match s.on_off() {
        Some(on) => one(format!("{label}{colon}{}", state(on)), act(on)),
        None => [true, false].into_iter().flat_map(|on| one(format!("{label}{colon}{}", state(on)), act(on))).collect(),
    };
    let tweak = |id: &'static str| move |on: bool| Act::Tweak(Tweak::Flag(id, on));

    // Things that carry their own words first; the generic ones (screen, music, PC) last.
    if s.is(TaskMgr) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        return one(k("winx.taskmgr"), Act::Launch(format!(r"{root}\System32\Taskmgr.exe")));
    }
    if s.is(Dnd) {
        return flag(ui(lang, "sysmenu.dnd"), &Act::Dnd);
    }
    if s.is(Mic) && s.any(&[On, Off, Mute, Unmute]) {
        let mute = s.any(&[Off, Mute]);
        return one(if mute { l("Couper le micro", "Mute the microphone") } else { l("Activer le micro", "Unmute the microphone") }, Act::MicMute(mute));
    }
    if s.is(Bluetooth) && s.on_off().is_some() {
        return flag(ui(lang, "sysmenu.bluetooth"), &|on| Act::Radio("bluetooth", on));
    }
    if s.is(Hotspot) && s.on_off().is_some() {
        return flag(ui(lang, "settings.toggleHotspot"), &Act::Hotspot);
    }
    if s.is(Wifi) && s.on_off().is_some() {
        return flag(ui(lang, "sysmenu.wifi"), &|on| Act::Radio("wifi", on));
    }
    if s.is(Lyrics) {
        return flag(ui(lang, "settings.showLyrics"), &tweak("lyrics"));
    }
    if s.is(Bulge) {
        return flag(ui(lang, "settings.soundWave"), &tweak("wave"));
    }
    if s.is(Game) && s.is(Mode) {
        return flag(ui(lang, "settings.gameMode"), &tweak("game"));
    }
    if s.is(Saver) && s.any(&[On, Off, Mode]) {
        return flag(ui(lang, "battery.saver"), &Act::BatterySaver);
    }
    if s.is(Ram) && s.is(Clean) {
        return one(l("Libérer la mémoire", "Free up memory"), Act::ClearRam);
    }
    if s.is(Clipboard) && s.any(&[Clean, Off]) {
        return vec![Say { title: l("Vider le presse-papiers", "Clear the clipboard history"), act: Act::ClipClear, confirm: true }];
    }
    if s.is(Shot) && s.only(&[Shot, Screen, Set, Open, Show, New, On]) {
        return one(l("Capture d'écran", "Screenshot"), Act::Open("ms-screenclip:".into()));
    }
    if s.is(Bright) || (s.is(Screen) && !s.is(Mode) && s.any(&[Dark, Light, Up, Down])) {
        // « un écran plus sombre »: the adjective gives the way.
        let level = if !s.is(Bright) && s.number.is_none() && s.any(&[Dark, Light]) { Some((if s.is(Dark) { -10 } else { 10 }, true)) } else { s.level() };
        let Some((v, step)) = level else { return Vec::new() };
        let title = format!("{}{colon}{}", ui(lang, "brightness.short"), percent(lang, v, step));
        return one(title, Act::BrightnessAll(v, step));
    }
    if s.any(&[Dark, Light]) && (s.any(&[Mode, Theme, On, Off, Set, Pc]) || s.has.len() == 1) {
        let dark = s.is(Dark) != s.is(Off);
        return one(if dark { l("Mode sombre", "Dark mode") } else { l("Mode clair", "Light mode") }, Act::DarkMode(dark));
    }
    if s.is(Desktop) && s.any(&[New, Next, Prev]) {
        return if s.is(New) {
            one(k("desktops.new"), Act::NewDesktop)
        } else if s.is(Next) {
            one(l("Bureau suivant", "Next desktop"), Act::DesktopStep(1))
        } else {
            one(l("Bureau précédent", "Previous desktop"), Act::DesktopStep(-1))
        };
    }
    if s.is(Settings) {
        return match s.is(Dock) {
            true => one(k("sysmenu.lucentSettings"), Act::LucentSettings),
            false if s.only(&[Settings, Open, Show, Pc, Set]) => one(k("sysmenu.windowsSettings"), Act::Open("ms-settings:".into())),
            false => Vec::new(),
        };
    }
    if let Some(hex) = s.colour {
        return if s.any(&[Colour, Dock, Set, Theme]) { one(k("settings.accent"), Act::Tweak(Tweak::Accent(hex.into()))) } else { Vec::new() };
    }
    if s.is(Dock) {
        return if s.any(&[Small, Down, Less]) {
            one(format!("{}{colon}{}", bi(lang, "Taille du dock", "Dock size"), ui(lang, "size.compact")), Act::Tweak(Tweak::Size("compact")))
        } else if s.any(&[Big, Up]) {
            one(format!("{}{colon}{}", bi(lang, "Taille du dock", "Dock size"), ui(lang, "size.large")), Act::Tweak(Tweak::Size("large")))
        } else if s.any(&[Hide, Show]) {
            let hide = s.is(Hide);
            one(format!("{}{colon}{}", ui(lang, "settings.autoHideDock"), state(hide)), Act::Tweak(Tweak::Flag("autohide", hide)))
        } else {
            Vec::new()
        };
    }
    for (w, label, target) in [
        (Downloads, ui(lang, "folders.downloads"), "downloads"),
        (Documents, tr(lang, Text::Documents), "documents"),
        (Pictures, tr(lang, Text::Pictures), "pictures"),
        (Trash, ui(lang, "folders.recycle"), "recycle-bin"),
    ] {
        if s.is(w) && s.only(&[w, Folder, Open, Play, On, Show]) {
            return one(format!("{} {label}", bi(lang, "Ouvrir", "Open")), Act::OpenTarget(target.into()));
        }
    }
    // Sound: a track's own controls win over the volume (« coupe la musique »).
    if s.is(Sound) || s.any(&[Mute, Unmute]) || (s.is(Music) && s.any(&[Up, Down, Less, Max, Half])) {
        if !s.only(&[Sound, Music, Mute, Unmute, Up, Down, More, Less, Max, Min, Half, On, Off, Set, Pc, Close, Big, Small, Shutdown, Open, Play]) {
            return Vec::new();
        }
        if let Some((v, step)) = s.level() {
            return one(format!("{}{colon}{}", ui(lang, "volume.title"), percent(lang, v, step)), if step { Act::VolumeStep(v) } else { Act::Volume(v as u32) });
        }
        return match (s.any(&[Mute, Off, Close]), s.any(&[Unmute, On])) {
            (_, true) => one(k("volume.unmute"), Act::Mute(false)),
            (true, _) => one(k("volume.mute"), Act::Mute(true)),
            _ => Vec::new(),
        };
    }
    if s.only(&[Music, Next, Prev, Pause, Play, Off, Close, On, Open, Set, Shutdown]) && (s.is(Music) || (s.only(&[Next, Prev, Pause, Set]) && s.any(&[Next, Prev, Pause]))) {
        let (f, e, c) = if s.is(Prev) {
            ("Titre précédent", "Previous track", MediaCommand::Previous)
        } else if s.is(Next) {
            ("Titre suivant", "Next track", MediaCommand::Next)
        } else if s.any(&[Pause, Off, Close]) {
            ("Mettre la musique en pause", "Pause the music", MediaCommand::Pause)
        } else if s.any(&[Play, On, Set]) {
            ("Lancer la musique", "Play the music", MediaCommand::Play)
        } else {
            return Vec::new();
        };
        return one(l(f, e), Act::Media(c));
    }
    let power = |key: &'static str, a: PowerAction| vec![Say { title: k(key), confirm: matches!(a, PowerAction::Restart | PowerAction::Shutdown), act: Act::Power(a) }];
    if s.is(Restart) && s.only(&[Restart, Pc, Set, On, Open]) {
        return power("sysmenu.restart", PowerAction::Restart);
    }
    if s.is(Lock) && s.only(&[Lock, Pc, Session, Screen, Set]) {
        return power("sysmenu.lock", PowerAction::Lock);
    }
    if s.is(Sleep) && s.only(&[Sleep, Pc, Set, Mode]) {
        return power("sysmenu.sleep", PowerAction::Sleep);
    }
    if s.only(&[Shutdown, Off, Close, Pc, Set]) && (s.is(Shutdown) || s.is(Pc) && s.any(&[Off, Close])) {
        return power("sysmenu.shutdown", PowerAction::Shutdown);
    }
    Vec::new()
}

fn percent(lang: Lang, v: i32, step: bool) -> String {
    let sp = if lang == Lang::Fr { " " } else { "" };
    if step { format!("{v:+}{sp}%") } else { format!("{v}{sp}%") }
}

/// What an « open … » / « find … » sentence is about (« ouvre moi spotify stp » -> spotify), as typed, and whether it
/// asked to search. The verb may come last (« spotify öffnen », « spotifyを開いて »).
pub fn subject(q: &str) -> Option<(String, bool)> {
    type Last = (String, Option<(String, bool)>);
    thread_local!(static LAST: RefCell<Last> = const { RefCell::new((String::new(), None)) });
    LAST.with_borrow_mut(|last| {
        if last.0 != q {
            *last = (q.to_string(), find_subject(q));
        }
        last.1.clone()
    })
}

fn find_subject(q: &str) -> Option<(String, bool)> {
    let mut text = q.to_string();
    let mut verb = None;
    for (w, s) in &vocab().inside {
        if matches!(w, Open | Search) && text.contains(s.as_str()) {
            verb = Some(*w);
            text = text.replace(s.as_str(), " ");
        }
    }
    if verb.is_some() {
        for p in ["ください", "を", "해줘", "줘", "을", "를", "请", "帮我"] {
            text = text.replace(p, " ");
        }
    }
    let text = text.replace(['\'', '’'], " ");
    let mut words: Vec<&str> = text.split_whitespace().collect();
    let kind = |w: &str| {
        let c = concepts(&norm(w.trim_matches(|c: char| !c.is_alphanumeric())), false);
        [Search, Open].into_iter().find(|v| c.contains(v))
    };
    let filler = |w: &&str| {
        let n = norm(w.trim_matches(|c: char| !c.is_alphanumeric()));
        n.is_empty() || vocab().words.iter().any(|(w, s)| *w == Filler && *s == n)
    };
    let trim = |words: &mut Vec<&str>| {
        while words.first().is_some_and(filler) {
            words.remove(0);
        }
        while words.last().is_some_and(filler) {
            words.pop();
        }
    };
    trim(&mut words);
    if verb.is_none() && words.len() >= 2 {
        if let Some(v) = kind(words[0]) {
            verb = Some(v);
            words.remove(0);
        } else if let Some(v) = kind(words[words.len() - 1]) {
            verb = Some(v);
            words.pop();
        }
    }
    trim(&mut words);
    let rest = words.join(" ");
    verb.filter(|_| !rest.is_empty()).map(|v| (rest, v == Search))
}

/// « cherche recette de crêpes sur youtube »: the page to open and its title.
fn web(q: &str, lang: Lang) -> Option<Say> {
    let (what, true) = subject(q)? else { return None };
    let words: Vec<&str> = what.split_whitespace().collect();
    let tube = words.iter().any(|w| near(&norm(w), "youtube").is_some());
    // The site, and the « sur » / « on » before it, are not part of the question.
    let mut kept: Vec<&str> = Vec::new();
    for w in words {
        let n = norm(w);
        if near(&n, "youtube").is_some() || near(&n, "google").is_some() || n == "internet" || n == "web" {
            while kept.last().is_some_and(|k| matches!(norm(k).as_str(), "sur" | "on" | "en" | "auf" | "su" | "no" | "op" | "в" | "le" | "the" | "el")) {
                kept.pop();
            }
        } else {
            kept.push(w);
        }
    }
    let what = kept.join(" ");
    if what.is_empty() {
        return None;
    }
    let (site, url) = if tube { ("YouTube", "https://www.youtube.com/results?search_query=") } else { (bi(lang, "le web", "the web"), "https://www.bing.com/search?q=") };
    let title = bi(lang, "Chercher « {what} » sur {site}", "Search {site} for {what}").replace("{site}", site).replace("{what}", &what);
    Some(Say { title, act: Act::Open(format!("{url}{}", super::search::encode(&what))), confirm: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(q: &str) -> Option<Act> {
        says(q, Lang::Fr).into_iter().next().map(|s| s.act)
    }

    fn all(want: Act, qs: &[&str]) {
        let wrong: Vec<_> = qs.iter().filter(|q| act(q).as_ref() != Some(&want)).map(|q| (*q, act(q), parse(q).has)).collect();
        assert!(wrong.is_empty(), "{want:?}: {wrong:?}");
    }

    #[test]
    fn volume_however_it_is_said() {
        all(Act::VolumeStep(10), &[
            "monte le son", "augmente un peu le volume stp", "mets le son plus fort", "plus fort", "j'entends rien", "ogmente le son", "augmante le volumme", "monte la musique",
            "turn up the volume", "louder please", "increse the volume", "sube el volumen", "mach lauter", "alza il volume", "aumenta o som", "geluid harder", "sesi yükselt", "прибавь звук", "сделай громче", "ارفع الصوت", "音量を上げて", "볼륨 올려줘", "把声音调高",
        ]);
        all(Act::VolumeStep(-10), &[
            "baisse le son", "mets le son plus bas", "c'est trop fort", "moins fort", "moins de bruit", "diminu le volume", "bais le son", "turn the volume down", "it's too loud", "baja el volumen", "leiser", "sesi azalt", "убавь громкость", "اخفض الصوت", "音量を下げて", "소리 줄여",
        ]);
        all(Act::Volume(50), &["volume 50", "mets le son à 50%", "monte le son à 50", "set volume to 50", "son à la moitié"]);
        all(Act::Volume(100), &["son a fond", "volume max", "mets le son au maximum"]);
        all(Act::VolumeStep(-5), &["baisse le son de 5", "lower the volume by 5"]);
        all(Act::Mute(true), &["coupe le son", "jveux pas de son", "mute", "silence", "eteins le son", "mute the sound", "ミュート", "静音"]);
        all(Act::Mute(false), &["remets le son", "unmute"]);
    }

    #[test]
    fn screen_radios_and_modes() {
        all(Act::BrightnessAll(10, true), &["augmente la luminosité", "ogmente la lumonisité", "monte la luminausité", "il fait trop sombre", "écran plus clair", "make the screen brighter", "sube el brillo", "яркость больше", "画面の明るさを上げて"]);
        all(Act::BrightnessAll(-10, true), &["baisse la luminosité", "écran plus sombre", "too bright", "dim the screen"]);
        all(Act::BrightnessAll(30, false), &["luminosité 30", "brightness to 30%"]);
        all(Act::Radio("bluetooth", false), &["coupe le bluetooth", "etein le blutooth", "desactive bluetoth", "turn off bluetooth", "apaga el bluetooth", "bluetooth aus", "выключи блютуз", "蓝牙关闭"]);
        all(Act::Radio("wifi", true), &["active le wifi", "alume le wi-fi", "connecte le wifi", "turn on wifi", "включи вайфай"]);
        all(Act::DarkMode(true), &["mode sombre", "mode sonbre", "active le mode nuit", "dark mode", "modo oscuro", "dunkler modus", "karanlık mod", "темный режим", "الوضع الداكن", "ダークモード", "深色模式"]);
        all(Act::DarkMode(false), &["mode clair", "désactive le mode sombre", "light mode"]);
        all(Act::MicMute(true), &["coupe le micro", "mute my mic", "mikrofon aus"]);
        all(Act::Dnd(true), &["active ne pas deranger", "turn on do not disturb"]);
    }

    #[test]
    fn music_power_and_places() {
        all(Act::Media(MediaCommand::Next), &["musique suivante", "chanson suivente", "change de musique", "passe la musique", "next song", "skip this track", "siguiente canción", "nächstes lied", "следующая песня", "次の曲", "다음 노래", "下一首歌"]);
        all(Act::Media(MediaCommand::Previous), &["remet la chanson d'avant", "chanson precedante", "play the previous song"]);
        all(Act::Media(MediaCommand::Pause), &["pause", "metti in pausa", "mets la musique en pause", "arrete la musique", "stop the music", "пауза"]);
        all(Act::Media(MediaCommand::Play), &["lance la musique", "mets la musique", "play music"]);
        all(Act::Power(PowerAction::Shutdown), &["eteins le pc", "éteindre l'ordinateur", "etein lordi", "shut down the computer", "turn off my pc", "apaga el ordenador", "bilgisayarı kapat", "выключи компьютер", "关机"]);
        all(Act::Power(PowerAction::Restart), &["redemarre le pc", "redemare lordinateur", "restart", "reinicia el pc", "перезагрузи компьютер", "再起動"]);
        all(Act::Power(PowerAction::Sleep), &["mets le pc en veille", "go to sleep"]);
        all(Act::Power(PowerAction::Lock), &["verouille le pc", "lock my computer", "sperre den bildschirm"]);
        assert!(says("éteins le pc", Lang::Fr)[0].confirm && says("restart", Lang::En)[0].confirm);
        assert_eq!(says("темный режим", Lang::Ru)[0].title, "Тёмный режим");
        all(Act::OpenTarget("downloads".into()), &["ouvre mes telechargement", "open downloads", "dossier téléchargements"]);
        all(Act::Open("ms-screenclip:".into()), &["capture d'écran", "fais une capture decran", "take a screenshot"]);
        all(Act::ClearRam, &["vide la ram", "libère la mémoire", "free up memory"]);
        all(Act::Tweak(Tweak::Size("large")), &["agrandis la barre", "make the dock bigger"]);
        all(Act::Tweak(Tweak::Accent("#FF453A".into())), &["mets la couleur en rouge", "barre en rouje", "cambia el color a rojo"]);
    }

    #[test]
    fn names_and_refusals_are_left_alone() {
        for q in ["chrome", "dark souls", "discord", "spotify", "obsidian", "visual studio", "n'éteins pas le pc", "don't shut down", "control panel", "photo vacances ete", "paint", "steam", "word", "lumiere blanche"] {
            assert_eq!(act(q), None, "{q} {:?}", parse(q).has);
        }
    }

    #[test]
    fn open_and_find_sentences_name_their_subject() {
        let s = |q: &str| subject(q).map(|(s, _)| s);
        for q in ["ouvre spotify", "ouvre moi spotify stp", "lance l'appli spotify", "ouvr spotify", "please open spotify", "spotify öffnen", "spotify'ı aç", "открой spotify", "spotifyを開いて", "打开spotify"] {
            assert!(s(q).is_some_and(|s| s.contains("spotify")), "{q} {:?}", s(q));
        }
        assert_eq!(s("ouvre cv.pdf").as_deref(), Some("cv.pdf"));
        assert_eq!(s("spotify"), None);
        assert_eq!(s("ouvre"), None);
        let w = web("cherche recette de crepes sur youtube", Lang::Fr).unwrap();
        assert_eq!(w.act, Act::Open("https://www.youtube.com/results?search_query=recette%20de%20crepes".into()));
        assert!(web("ouvre spotify", Lang::Fr).is_none());
    }
}
