//! Backend-side strings (tray menu, window titles, native toasts) in the 17 UI languages. Everything
//! else is localized in the webviews (`src/i18n/translations.ts`); keep the two in sync when wording
//! changes. The table is `[[&str; TEXTS]; LANGS]`: a missing translation does not compile.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Fr,
    En,
    Es,
    De,
    Tr,
    Ar,
    Ja,
    Pt,
    It,
    Ru,
    Ko,
    Zh,
    Nl,
    Fa,
    Uk,
    Pl,
    He,
}

/// Settings codes (`Settings.language`), same order as `Lang`.
const CODES: [&str; 17] = ["fr", "en", "es", "de", "tr", "ar", "ja", "pt", "it", "ru", "ko", "zh", "nl", "fa", "uk", "pl", "he"];
const LANGS: [Lang; 17] = [Lang::Fr, Lang::En, Lang::Es, Lang::De, Lang::Tr, Lang::Ar, Lang::Ja, Lang::Pt, Lang::It, Lang::Ru, Lang::Ko, Lang::Zh, Lang::Nl, Lang::Fa, Lang::Uk, Lang::Pl, Lang::He];

impl Lang {
    /// Case-insensitive like the UI's `normalizeLang`; French for anything unknown.
    pub fn parse(code: &str) -> Lang {
        CODES.iter().position(|c| c.eq_ignore_ascii_case(code)).map_or(Lang::Fr, |i| LANGS[i])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text {
    TraySettings,
    TrayAddWidgets,
    TrayRestore,
    TrayRestoreQuit,
    PickerTitle,
    SettingsTitle,
    ToastTaskbarRestored,
    ToastTaskbarRestoredSub,
    /// Start menu (lucent-obsidian SystemMenu): its All apps list and quick folders.
    AllApps,
    Documents,
    Pictures,
    /// Settings (lucent-obsidian): native-only labels.
    Shortcuts,
    StartButton,
    ButtonWidth,
    About,
    Credits,
    /// Settings › About: updates and diagnostics (lucent-obsidian).
    UpdatesTitle,
    UpdateChecking,
    UpdateNoRelease,
    UpdateAvailable,
    UpdateDownload,
    UpdateVerified,
    UpdateInstall,
    DiagTitle,
    DiagExport,
    DiagScreens,
    DiagMemory,
    DiagErrors,
    DiagRender,
}

/// One row per `Lang`, one column per `Text`, in declaration order.
const TABLE: [[&str; 29]; 17] = [
    // fr
    [
        "Paramètres…",
        "Ajouter des widgets…",
        "Restaurer la barre des tâches",
        "Restaurer la barre des tâches et quitter",
        "Ajouter des widgets",
        "Paramètres Lucent",
        "Barre des tâches Windows restaurée",
        "Ctrl + Alt + Maj + R · Lucent reste ouvert",
        "Toutes les applications",
        "Documents",
        "Images",
        "Raccourcis clavier",
        "Bouton Démarrer",
        "Largeur",
        "À propos",
        "Crédits",
        "Mises à jour",
        "Recherche…",
        "Aucune version de Lucent Obsidian n'est encore publiée",
        "La version {version} est disponible",
        "Télécharger et vérifier",
        "SHA-256 et signature vérifiés",
        "Installer et redémarrer",
        "Diagnostic",
        "Exporter le diagnostic",
        "Écrans",
        "Mémoire utilisée",
        "Erreurs récentes",
        "Rendu",
    ],
    // en
    [
        "Settings…",
        "Add Widgets…",
        "Restore Windows Taskbar",
        "Restore Windows Taskbar & Quit",
        "Add Widgets",
        "Lucent Settings",
        "Windows taskbar restored",
        "Ctrl + Alt + Shift + R · Lucent keeps running",
        "All apps",
        "Documents",
        "Pictures",
        "Keyboard shortcuts",
        "Start button",
        "Width",
        "About",
        "Credits",
        "Updates",
        "Checking…",
        "No Lucent Obsidian release has been published yet",
        "Version {version} is available",
        "Download and verify",
        "SHA-256 and signature verified",
        "Install and restart",
        "Diagnostics",
        "Export diagnostics",
        "Screens",
        "Memory use",
        "Recent errors",
        "Rendering",
    ],
    // es
    [
        "Configuración…",
        "Añadir widgets…",
        "Restaurar la barra de tareas",
        "Restaurar la barra de tareas y salir",
        "Añadir widgets",
        "Configuración de Lucent",
        "Barra de tareas de Windows restaurada",
        "Ctrl + Alt + Mayús + R · Lucent sigue abierto",
        "Todas las aplicaciones",
        "Documentos",
        "Imágenes",
        "Atajos de teclado",
        "Botón Inicio",
        "Anchura",
        "Acerca de",
        "Créditos",
        "Actualizaciones",
        "Buscando…",
        "Aún no se ha publicado ninguna versión de Lucent Obsidian",
        "La versión {version} está disponible",
        "Descargar y verificar",
        "SHA-256 y firma verificados",
        "Instalar y reiniciar",
        "Diagnóstico",
        "Exportar diagnóstico",
        "Pantallas",
        "Memoria usada",
        "Errores recientes",
        "Renderizado",
    ],
    // de
    [
        "Einstellungen…",
        "Widgets hinzufügen…",
        "Taskleiste wiederherstellen",
        "Taskleiste wiederherstellen und beenden",
        "Widgets hinzufügen",
        "Lucent-Einstellungen",
        "Windows-Taskleiste wiederhergestellt",
        "Strg + Alt + Umschalt + R · Lucent läuft weiter",
        "Alle Apps",
        "Dokumente",
        "Bilder",
        "Tastenkürzel",
        "Start-Schaltfläche",
        "Breite",
        "Info",
        "Danksagungen",
        "Updates",
        "Wird geprüft…",
        "Es wurde noch keine Version von Lucent Obsidian veröffentlicht",
        "Version {version} ist verfügbar",
        "Herunterladen und prüfen",
        "SHA-256 und Signatur geprüft",
        "Installieren und neu starten",
        "Diagnose",
        "Diagnose exportieren",
        "Bildschirme",
        "Speichernutzung",
        "Letzte Fehler",
        "Darstellung",
    ],
    // tr
    [
        "Ayarlar…",
        "Widget ekle…",
        "Görev çubuğunu geri yükle",
        "Görev çubuğunu geri yükle ve çık",
        "Widget ekle",
        "Lucent Ayarları",
        "Windows görev çubuğu geri yüklendi",
        "Ctrl + Alt + Shift + R · Lucent çalışmaya devam ediyor",
        "Tüm uygulamalar",
        "Belgeler",
        "Resimler",
        "Klavye kısayolları",
        "Başlat düğmesi",
        "Genişlik",
        "Hakkında",
        "Teşekkürler",
        "Güncellemeler",
        "Denetleniyor…",
        "Henüz yayımlanmış bir Lucent Obsidian sürümü yok",
        "{version} sürümü kullanılabilir",
        "İndir ve doğrula",
        "SHA-256 ve imza doğrulandı",
        "Yükle ve yeniden başlat",
        "Tanılama",
        "Tanılamayı dışa aktar",
        "Ekranlar",
        "Bellek kullanımı",
        "Son hatalar",
        "İşleme",
    ],
    // ar
    [
        "الإعدادات…",
        "إضافة أدوات…",
        "استعادة شريط المهام",
        "استعادة شريط المهام والخروج",
        "إضافة أدوات",
        "إعدادات Lucent",
        "تمت استعادة شريط مهام Windows",
        "Ctrl + Alt + Shift + R · يبقى Lucent قيد التشغيل",
        "كل التطبيقات",
        "المستندات",
        "الصور",
        "اختصارات لوحة المفاتيح",
        "زر البدء",
        "العرض",
        "حول",
        "شكر وتقدير",
        "التحديثات",
        "جارٍ التحقق…",
        "لم يُنشر أي إصدار من Lucent Obsidian بعد",
        "الإصدار {version} متاح",
        "تنزيل وتحقق",
        "تم التحقق من SHA-256 والتوقيع",
        "ثبّت وأعد التشغيل",
        "التشخيص",
        "تصدير التشخيص",
        "الشاشات",
        "استخدام الذاكرة",
        "الأخطاء الأخيرة",
        "العرض",
    ],
    // ja
    [
        "設定…",
        "ウィジェットを追加…",
        "タスクバーを元に戻す",
        "タスクバーを元に戻して終了",
        "ウィジェットを追加",
        "Lucent の設定",
        "Windows のタスクバーを元に戻しました",
        "Ctrl + Alt + Shift + R · Lucent は動作を続けます",
        "すべてのアプリ",
        "ドキュメント",
        "ピクチャ",
        "キーボード ショートカット",
        "スタート ボタン",
        "幅",
        "情報",
        "クレジット",
        "アップデート",
        "確認中…",
        "Lucent Obsidian のリリースはまだ公開されていません",
        "バージョン {version} が利用可能です",
        "ダウンロードして検証",
        "SHA-256 と署名を確認済み",
        "インストールして再起動",
        "診断",
        "診断をエクスポート",
        "画面",
        "メモリ使用量",
        "最近のエラー",
        "描画",
    ],
    // pt (Brasil)
    [
        "Configurações…",
        "Adicionar widgets…",
        "Restaurar a barra de tarefas",
        "Restaurar a barra de tarefas e sair",
        "Adicionar widgets",
        "Configurações do Lucent",
        "Barra de tarefas do Windows restaurada",
        "Ctrl + Alt + Shift + R · O Lucent continua aberto",
        "Todos os aplicativos",
        "Documentos",
        "Imagens",
        "Atalhos de teclado",
        "Botão Iniciar",
        "Largura",
        "Sobre",
        "Créditos",
        "Atualizações",
        "Verificando…",
        "Nenhuma versão do Lucent Obsidian foi publicada ainda",
        "A versão {version} está disponível",
        "Baixar e verificar",
        "SHA-256 e assinatura verificados",
        "Instalar e reiniciar",
        "Diagnóstico",
        "Exportar diagnóstico",
        "Telas",
        "Memória usada",
        "Erros recentes",
        "Renderização",
    ],
    // it
    [
        "Impostazioni…",
        "Aggiungi widget…",
        "Ripristina la barra delle applicazioni",
        "Ripristina la barra delle applicazioni ed esci",
        "Aggiungi widget",
        "Impostazioni di Lucent",
        "Barra delle applicazioni ripristinata",
        "Ctrl + Alt + Maiusc + R · Lucent resta aperto",
        "Tutte le app",
        "Documenti",
        "Immagini",
        "Scorciatoie da tastiera",
        "Pulsante Start",
        "Larghezza",
        "Informazioni",
        "Riconoscimenti",
        "Aggiornamenti",
        "Verifica in corso…",
        "Nessuna versione di Lucent Obsidian è stata ancora pubblicata",
        "La versione {version} è disponibile",
        "Scarica e verifica",
        "SHA-256 e firma verificati",
        "Installa e riavvia",
        "Diagnostica",
        "Esporta diagnostica",
        "Schermi",
        "Memoria usata",
        "Errori recenti",
        "Rendering",
    ],
    // ru
    [
        "Параметры…",
        "Добавить виджеты…",
        "Восстановить панель задач",
        "Восстановить панель задач и выйти",
        "Добавить виджеты",
        "Параметры Lucent",
        "Панель задач Windows восстановлена",
        "Ctrl + Alt + Shift + R · Lucent продолжает работать",
        "Все приложения",
        "Документы",
        "Изображения",
        "Сочетания клавиш",
        "Кнопка «Пуск»",
        "Ширина",
        "О программе",
        "Благодарности",
        "Обновления",
        "Проверка…",
        "Выпусков Lucent Obsidian пока нет",
        "Доступна версия {version}",
        "Скачать и проверить",
        "SHA-256 и подпись проверены",
        "Установить и перезапустить",
        "Диагностика",
        "Экспорт диагностики",
        "Экраны",
        "Использование памяти",
        "Недавние ошибки",
        "Отрисовка",
    ],
    // ko
    [
        "설정…",
        "위젯 추가…",
        "작업 표시줄 복원",
        "작업 표시줄 복원 후 종료",
        "위젯 추가",
        "Lucent 설정",
        "Windows 작업 표시줄이 복원되었습니다",
        "Ctrl + Alt + Shift + R · Lucent는 계속 실행됩니다",
        "모든 앱",
        "문서",
        "사진",
        "바로 가기 키",
        "시작 단추",
        "너비",
        "정보",
        "크레딧",
        "업데이트",
        "확인 중…",
        "아직 게시된 Lucent Obsidian 릴리스가 없습니다",
        "버전 {version}을(를) 사용할 수 있습니다",
        "다운로드 및 확인",
        "SHA-256 및 서명 확인됨",
        "설치 후 다시 시작",
        "진단",
        "진단 내보내기",
        "화면",
        "메모리 사용량",
        "최근 오류",
        "렌더링",
    ],
    // zh (简体)
    [
        "设置…",
        "添加小组件…",
        "还原任务栏",
        "还原任务栏并退出",
        "添加小组件",
        "Lucent 设置",
        "已还原 Windows 任务栏",
        "Ctrl + Alt + Shift + R · Lucent 仍在运行",
        "所有应用",
        "文档",
        "图片",
        "键盘快捷键",
        "开始按钮",
        "宽度",
        "关于",
        "致谢",
        "更新",
        "正在检查…",
        "尚未发布 Lucent Obsidian 版本",
        "版本 {version} 可用",
        "下载并验证",
        "SHA-256 和签名已验证",
        "安装并重启",
        "诊断",
        "导出诊断",
        "屏幕",
        "内存占用",
        "最近的错误",
        "渲染",
    ],
    // nl
    [
        "Instellingen…",
        "Widgets toevoegen…",
        "Taakbalk terugzetten",
        "Taakbalk terugzetten en afsluiten",
        "Widgets toevoegen",
        "Instellingen van Lucent",
        "Windows-taakbalk teruggezet",
        "Ctrl + Alt + Shift + R · Lucent blijft actief",
        "Alle apps",
        "Documenten",
        "Afbeeldingen",
        "Sneltoetsen",
        "Startknop",
        "Breedte",
        "Over",
        "Credits",
        "Updates",
        "Controleren…",
        "Er is nog geen versie van Lucent Obsidian gepubliceerd",
        "Versie {version} is beschikbaar",
        "Downloaden en controleren",
        "SHA-256 en handtekening gecontroleerd",
        "Installeren en herstarten",
        "Diagnose",
        "Diagnose exporteren",
        "Schermen",
        "Geheugengebruik",
        "Recente fouten",
        "Weergave",
    ],
    // fa
    [
        "تنظیمات…",
        "افزودن ابزارک‌ها…",
        "بازیابی نوار وظیفه ویندوز",
        "بازیابی نوار وظیفه ویندوز و خروج",
        "افزودن ابزارک‌ها",
        "تنظیمات Lucent",
        "نوار وظیفه ویندوز بازیابی شد",
        "Ctrl + Alt + Shift + R · Lucent باز می‌ماند",
        "همه برنامه‌ها",
        "اسناد",
        "تصاویر",
        "میان‌برهای صفحه‌کلید",
        "دکمه شروع",
        "عرض",
        "درباره",
        "قدردانی",
        "به‌روزرسانی‌ها",
        "در حال بررسی…",
        "هنوز نسخه‌ای از Lucent Obsidian منتشر نشده است",
        "نسخهٔ {version} در دسترس است",
        "دانلود و بررسی",
        "SHA-256 و امضا تأیید شد",
        "نصب و راه‌اندازی دوباره",
        "عیب‌یابی",
        "خروجی گرفتن از عیب‌یابی",
        "صفحه‌ها",
        "مصرف حافظه",
        "خطاهای اخیر",
        "رندر",
    ],
    // uk
    [
        "Параметри…",
        "Додати віджети…",
        "Відновити панель завдань",
        "Відновити панель завдань і вийти",
        "Додати віджети",
        "Параметри Lucent",
        "Панель завдань Windows відновлено",
        "Ctrl + Alt + Shift + R · Lucent працює далі",
        "Усі застосунки",
        "Документи",
        "Зображення",
        "Сполучення клавіш",
        "Кнопка «Пуск»",
        "Ширина",
        "Про програму",
        "Подяки",
        "Оновлення",
        "Перевірка…",
        "Випусків Lucent Obsidian поки немає",
        "Доступна версія {version}",
        "Завантажити й перевірити",
        "SHA-256 і підпис перевірено",
        "Установити й перезапустити",
        "Діагностика",
        "Експорт діагностики",
        "Екрани",
        "Використання пам'яті",
        "Нещодавні помилки",
        "Відтворення",
    ],
    // pl
    [
        "Ustawienia…",
        "Dodaj widżety…",
        "Przywróć pasek zadań Windows",
        "Przywróć pasek zadań Windows i wyjdź",
        "Dodaj widżety",
        "Ustawienia Lucent",
        "Przywrócono pasek zadań Windows",
        "Ctrl + Alt + Shift + R · Lucent działa dalej",
        "Wszystkie aplikacje",
        "Dokumenty",
        "Obrazy",
        "Skróty klawiszowe",
        "Przycisk Start",
        "Szerokość",
        "O programie",
        "Podziękowania",
        "Aktualizacje",
        "Sprawdzanie…",
        "Nie opublikowano jeszcze żadnej wersji Lucent Obsidian",
        "Dostępna jest wersja {version}",
        "Pobierz i zweryfikuj",
        "SHA-256 i podpis zweryfikowane",
        "Zainstaluj i uruchom ponownie",
        "Diagnostyka",
        "Eksportuj diagnostykę",
        "Ekrany",
        "Użycie pamięci",
        "Ostatnie błędy",
        "Renderowanie",
    ],
    // he
    [
        "הגדרות…",
        "הוספת ווידג'טים…",
        "שחזור שורת המשימות של Windows",
        "שחזור שורת המשימות של Windows ויציאה",
        "הוספת ווידג'טים",
        "הגדרות Lucent",
        "שורת המשימות של Windows שוחזרה",
        "Ctrl + Alt + Shift + R · Lucent ממשיך לפעול",
        "כל האפליקציות",
        "מסמכים",
        "תמונות",
        "קיצורי מקלדת",
        "לחצן התחל",
        "רוחב",
        "אודות",
        "קרדיטים",
        "עדכונים",
        "בודק…",
        "עדיין לא פורסמה גרסה של Lucent Obsidian",
        "גרסה {version} זמינה",
        "הורדה ואימות",
        "SHA-256 והחתימה אומתו",
        "התקנה והפעלה מחדש",
        "אבחון",
        "ייצוא האבחון",
        "מסכים",
        "שימוש בזיכרון",
        "שגיאות אחרונות",
        "עיבוד גרפי",
    ],
];

pub fn tr(lang: Lang, text: Text) -> &'static str {
    TABLE[lang as usize][text as usize]
}

/// Strings of the native dock (lucent-obsidian): the webview dictionary keys in DOCK_KEYS, same order, same
/// wording in every language (checked against src/i18n by dock_strings_match_the_webview_dictionaries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dock {
    Open,
    NewWindow,
    Pin,
    Unpin,
    CloseWindow,
    CloseWindows,
    NoApps,
    Settings,
    RestoreQuit,
    ShowDesktop,
    StartButton,
    /// Window preview card: a minimized window (no live thumbnail).
    Minimized,
}

/// The src/i18n/translations.ts key of each Dock string.
pub const DOCK_KEYS: [&str; 12] = ["apps.open", "apps.newWindow", "apps.pin", "apps.unpin", "apps.closeWindow", "apps.closeWindows", "apps.none", "menu.settings", "menu.quit", "dock.showDesktop", "sysmenu.button", "preview.minimized"];

const DOCK_TABLE: [[&str; 12]; 17] = [
    // fr
    [
        "Ouvrir",
        "Nouvelle fenêtre",
        "Épingler à Lucent",
        "Désépingler de Lucent",
        "Fermer la fenêtre",
        "Fermer toutes les fenêtres",
        "Aucune application",
        "Paramètres",
        "Restaurer la barre des tâches et quitter",
        "Afficher le bureau",
        "Démarrer et système",
        "Réduite",
    ],
    // en
    [
        "Open",
        "New window",
        "Pin to Lucent",
        "Unpin from Lucent",
        "Close window",
        "Close all windows",
        "No apps",
        "Settings",
        "Restore Windows Taskbar & Quit",
        "Show desktop",
        "Start and system",
        "Minimized",
    ],
    // es
    [
        "Abrir",
        "Nueva ventana",
        "Anclar a Lucent",
        "Desanclar de Lucent",
        "Cerrar ventana",
        "Cerrar todas las ventanas",
        "Sin aplicaciones",
        "Ajustes",
        "Restaurar la barra de tareas y salir",
        "Mostrar el escritorio",
        "Inicio y sistema",
        "Minimizada",
    ],
    // de
    [
        "Öffnen",
        "Neues Fenster",
        "An Lucent anheften",
        "Von Lucent lösen",
        "Fenster schließen",
        "Alle Fenster schließen",
        "Keine Apps",
        "Einstellungen",
        "Taskleiste wiederherstellen und beenden",
        "Desktop anzeigen",
        "Start und System",
        "Minimiert",
    ],
    // tr
    [
        "Aç",
        "Yeni pencere",
        "Lucent'a sabitle",
        "Lucent'tan kaldır",
        "Pencereyi kapat",
        "Tüm pencereleri kapat",
        "Uygulama yok",
        "Ayarlar",
        "Görev çubuğunu geri yükle ve çık",
        "Masaüstünü göster",
        "Başlat ve sistem",
        "Simge durumunda",
    ],
    // ar
    [
        "فتح",
        "نافذة جديدة",
        "تثبيت في Lucent",
        "إلغاء التثبيت من Lucent",
        "إغلاق النافذة",
        "إغلاق كل النوافذ",
        "لا توجد تطبيقات",
        "الإعدادات",
        "استعادة شريط المهام والخروج",
        "إظهار سطح المكتب",
        "ابدأ والنظام",
        "مصغّرة",
    ],
    // ja
    [
        "開く",
        "新しいウィンドウ",
        "Lucent にピン留め",
        "Lucent からピン留めを外す",
        "ウィンドウを閉じる",
        "すべてのウィンドウを閉じる",
        "アプリなし",
        "設定",
        "タスクバーを復元して終了",
        "デスクトップを表示",
        "スタートとシステム",
        "最小化",
    ],
    // pt
    [
        "Abrir",
        "Nova janela",
        "Fixar no Lucent",
        "Desafixar do Lucent",
        "Fechar janela",
        "Fechar todas as janelas",
        "Nenhum aplicativo",
        "Configurações",
        "Restaurar a barra de tarefas e sair",
        "Mostrar a área de trabalho",
        "Iniciar e sistema",
        "Minimizada",
    ],
    // it
    [
        "Apri",
        "Nuova finestra",
        "Aggiungi a Lucent",
        "Rimuovi da Lucent",
        "Chiudi finestra",
        "Chiudi tutte le finestre",
        "Nessuna app",
        "Impostazioni",
        "Ripristina la barra delle applicazioni ed esci",
        "Mostra il desktop",
        "Start e sistema",
        "Ridotta a icona",
    ],
    // ru
    [
        "Открыть",
        "Новое окно",
        "Закрепить в Lucent",
        "Открепить от Lucent",
        "Закрыть окно",
        "Закрыть все окна",
        "Нет приложений",
        "Настройки",
        "Вернуть панель задач и выйти",
        "Показать рабочий стол",
        "Пуск и система",
        "Свёрнуто",
    ],
    // ko
    [
        "열기",
        "새 창",
        "Lucent에 고정",
        "Lucent에서 고정 해제",
        "창 닫기",
        "모든 창 닫기",
        "앱 없음",
        "설정",
        "작업 표시줄 복원 후 종료",
        "바탕 화면 보기",
        "시작 및 시스템",
        "최소화됨",
    ],
    // zh
    [
        "打开",
        "新窗口",
        "固定到 Lucent",
        "从 Lucent 取消固定",
        "关闭窗口",
        "关闭所有窗口",
        "没有应用",
        "设置",
        "还原任务栏并退出",
        "显示桌面",
        "开始和系统",
        "已最小化",
    ],
    // nl
    [
        "Openen",
        "Nieuw venster",
        "Vastmaken aan Lucent",
        "Losmaken van Lucent",
        "Venster sluiten",
        "Alle vensters sluiten",
        "Geen apps",
        "Instellingen",
        "Windows-taakbalk herstellen en afsluiten",
        "Bureaublad tonen",
        "Start en systeem",
        "Geminimaliseerd",
    ],
    // fa
    [
        "باز کردن",
        "پنجره جدید",
        "سنجاق به Lucent",
        "برداشتن سنجاق از Lucent",
        "بستن پنجره",
        "بستن همه پنجره‌ها",
        "برنامه‌ای نیست",
        "تنظیمات",
        "بازیابی نوار وظیفه ویندوز و خروج",
        "نمایش دسکتاپ",
        "شروع و سیستم",
        "کوچک‌شده",
    ],
    // uk
    [
        "Відкрити",
        "Нове вікно",
        "Закріпити в Lucent",
        "Відкріпити від Lucent",
        "Закрити вікно",
        "Закрити всі вікна",
        "Немає застосунків",
        "Налаштування",
        "Повернути панель завдань і вийти",
        "Показати робочий стіл",
        "Пуск і система",
        "Згорнуто",
    ],
    // pl
    [
        "Otwórz",
        "Nowe okno",
        "Przypnij do Lucent",
        "Odepnij z Lucent",
        "Zamknij okno",
        "Zamknij wszystkie okna",
        "Brak aplikacji",
        "Ustawienia",
        "Przywróć pasek zadań Windows i wyjdź",
        "Pokaż pulpit",
        "Start i system",
        "Zminimalizowane",
    ],
    // he
    [
        "פתיחה",
        "חלון חדש",
        "הצמדה ל-Lucent",
        "ביטול הצמדה מ-Lucent",
        "סגירת החלון",
        "סגירת כל החלונות",
        "אין אפליקציות",
        "הגדרות",
        "שחזור שורת המשימות של Windows ויציאה",
        "הצגת שולחן העבודה",
        "תפריט התחל והמערכת",
        "ממוזער",
    ],
];

pub fn dock(lang: Lang, text: Dock) -> &'static str {
    DOCK_TABLE[lang as usize][text as usize]
}

impl Lang {
    /// Right-to-left UI (Arabic, Persian, Hebrew): the dock flow and the menus are mirrored.
    pub fn is_rtl(self) -> bool {
        matches!(self, Lang::Ar | Lang::Fa | Lang::He)
    }

    /// The settings code ("fr", "ar"…).
    pub fn code(self) -> &'static str {
        CODES[self as usize]
    }
}
mod dict;
pub use dict::{bi, ui, ui_dyn, ui_fill};

#[cfg(test)]
mod tests {
    use super::*;
    use super::dict::pairs;

    const TEXTS: [Text; 29] = [
        Text::UpdatesTitle,
        Text::UpdateChecking,
        Text::UpdateNoRelease,
        Text::UpdateAvailable,
        Text::UpdateDownload,
        Text::UpdateVerified,
        Text::UpdateInstall,
        Text::DiagTitle,
        Text::DiagExport,
        Text::DiagScreens,
        Text::DiagMemory,
        Text::DiagErrors,
        Text::DiagRender,
        Text::Shortcuts,
        Text::StartButton,
        Text::ButtonWidth,
        Text::About,
        Text::Credits,
        Text::AllApps,
        Text::Documents,
        Text::Pictures,
        Text::TraySettings,
        Text::TrayAddWidgets,
        Text::TrayRestore,
        Text::TrayRestoreQuit,
        Text::PickerTitle,
        Text::SettingsTitle,
        Text::ToastTaskbarRestored,
        Text::ToastTaskbarRestoredSub,
    ];

    #[test]
    fn every_ui_language_parses_and_french_is_the_default() {
        for (i, code) in CODES.iter().enumerate() {
            assert_eq!(Lang::parse(code), LANGS[i]);
            assert_eq!(LANGS[i] as usize, i, "LANGS out of order at {code}");
        }
        assert_eq!(Lang::parse("EN"), Lang::En);
        assert_eq!(Lang::parse("de"), Lang::De);
        assert_eq!(Lang::parse(""), Lang::Fr);
        assert_eq!(Lang::parse("xx"), Lang::Fr);
    }

    #[test]
    fn every_language_has_every_string() {
        for lang in LANGS {
            for text in TEXTS {
                assert!(!tr(lang, text).trim().is_empty(), "{lang:?} {text:?} is empty");
            }
            // The hotkey hint keeps the shortcut; Lucent stays a brand name everywhere.
            assert!(tr(lang, Text::ToastTaskbarRestoredSub).contains("R ·"));
            assert!(tr(lang, Text::SettingsTitle).contains("Lucent"));
        }
    }

    fn placeholders(v: &str) -> Vec<&str> {
        let mut out: Vec<&str> = v
            .match_indices('{')
            .filter_map(|(i, _)| {
                let rest = &v[i + 1..];
                let end = rest.find('}')?;
                let name = &rest[..end];
                (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(name)
            })
            .collect();
        out.sort_unstable();
        out
    }

    #[test]
    fn every_ui_language_has_every_key_with_the_same_placeholders() {
        let base = include_str!("../i18n/translations.ts");
        let en = pairs(base, "const en = {");
        assert!(en.len() > 800, "only {} English keys parsed", en.len());
        let locales = [
            ("fr", pairs(base, "const fr: Dictionary = {")),
            ("es", pairs(include_str!("../i18n/locales/es.ts"), "= {")),
            ("de", pairs(include_str!("../i18n/locales/de.ts"), "= {")),
            ("tr", pairs(include_str!("../i18n/locales/tr.ts"), "= {")),
            ("ar", pairs(include_str!("../i18n/locales/ar.ts"), "= {")),
            ("ja", pairs(include_str!("../i18n/locales/ja.ts"), "= {")),
            ("pt", pairs(include_str!("../i18n/locales/pt.ts"), "= {")),
            ("it", pairs(include_str!("../i18n/locales/it.ts"), "= {")),
            ("ru", pairs(include_str!("../i18n/locales/ru.ts"), "= {")),
            ("ko", pairs(include_str!("../i18n/locales/ko.ts"), "= {")),
            ("zh", pairs(include_str!("../i18n/locales/zh.ts"), "= {")),
            ("nl", pairs(include_str!("../i18n/locales/nl.ts"), "= {")),
            ("fa", pairs(include_str!("../i18n/locales/fa.ts"), "= {")),
            ("uk", pairs(include_str!("../i18n/locales/uk.ts"), "= {")),
            ("pl", pairs(include_str!("../i18n/locales/pl.ts"), "= {")),
            ("he", pairs(include_str!("../i18n/locales/he.ts"), "= {")),
        ];
        assert_eq!(locales.len() + 1, CODES.len(), "a UI language has no dictionary here");
        let en_map: std::collections::HashMap<_, _> = en.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        for (lang, dict) in &locales {
            let mut seen = std::collections::HashSet::new();
            for (k, v) in dict {
                assert!(seen.insert(k.as_str()), "{lang}: duplicate key {k}");
                let en_v = en_map.get(k.as_str()).unwrap_or_else(|| panic!("{lang}: unknown key {k}"));
                assert!(!v.trim().is_empty(), "{lang}: {k} is empty");
                assert_eq!(placeholders(v), placeholders(en_v), "{lang}: {k} placeholders differ");
            }
            let missing: Vec<_> = en.iter().map(|(k, _)| k.as_str()).filter(|k| !seen.contains(k)).collect();
            assert!(missing.is_empty(), "{lang}: missing {missing:?}");
        }
        assert_eq!(placeholders("Hi {name}, {n} × {w}"), ["n", "name", "w"]);
    }

    #[test]
    fn dock_strings_match_the_webview_dictionaries() {
        let base = include_str!("../i18n/translations.ts");
        let dicts = [
            ("fr", pairs(base, "const fr: Dictionary = {")),
            ("en", pairs(base, "const en = {")),
            ("es", pairs(include_str!("../i18n/locales/es.ts"), "= {")),
            ("de", pairs(include_str!("../i18n/locales/de.ts"), "= {")),
            ("tr", pairs(include_str!("../i18n/locales/tr.ts"), "= {")),
            ("ar", pairs(include_str!("../i18n/locales/ar.ts"), "= {")),
            ("ja", pairs(include_str!("../i18n/locales/ja.ts"), "= {")),
            ("pt", pairs(include_str!("../i18n/locales/pt.ts"), "= {")),
            ("it", pairs(include_str!("../i18n/locales/it.ts"), "= {")),
            ("ru", pairs(include_str!("../i18n/locales/ru.ts"), "= {")),
            ("ko", pairs(include_str!("../i18n/locales/ko.ts"), "= {")),
            ("zh", pairs(include_str!("../i18n/locales/zh.ts"), "= {")),
            ("nl", pairs(include_str!("../i18n/locales/nl.ts"), "= {")),
            ("fa", pairs(include_str!("../i18n/locales/fa.ts"), "= {")),
            ("uk", pairs(include_str!("../i18n/locales/uk.ts"), "= {")),
            ("pl", pairs(include_str!("../i18n/locales/pl.ts"), "= {")),
            ("he", pairs(include_str!("../i18n/locales/he.ts"), "= {")),
        ];
        let texts = [Dock::Open, Dock::NewWindow, Dock::Pin, Dock::Unpin, Dock::CloseWindow, Dock::CloseWindows, Dock::NoApps, Dock::Settings, Dock::RestoreQuit, Dock::ShowDesktop, Dock::StartButton, Dock::Minimized];
        for (code, dict) in &dicts {
            let lang = Lang::parse(code);
            assert_eq!(lang.code(), *code);
            for text in texts {
                let key = DOCK_KEYS[text as usize];
                let ts = &dict.iter().find(|(k, _)| k == key).unwrap_or_else(|| panic!("{code}: no {key}")).1;
                assert_eq!(dock(lang, text), ts, "{code} {key}");
            }
        }
        assert!(Lang::Ar.is_rtl() && Lang::Fa.is_rtl() && Lang::He.is_rtl() && !Lang::Fr.is_rtl() && !Lang::En.is_rtl());
    }

    #[test]
    fn tray_strings_switch_with_the_language() {
        assert_eq!(tr(Lang::Fr, Text::TrayRestoreQuit), "Restaurer la barre des tâches et quitter");
        assert_eq!(tr(Lang::En, Text::TrayRestoreQuit), "Restore Windows Taskbar & Quit");
        assert_eq!(tr(Lang::De, Text::TraySettings), "Einstellungen…");
        assert_ne!(tr(Lang::Fr, Text::TraySettings), tr(Lang::En, Text::TraySettings));
    }
}
