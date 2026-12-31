//! All that the app says, in English, Simplified Chinese, Traditional Chinese and Japanese. Not here
//! are the names of keys and programs, and details of errors that only help to look them up.
//!
//! A line has 62 cells in the larger font, and a full-width character takes two of them.

use crate::fixed::Line;
use crate::i18n::{Language, Text, language};
use crate::words;

macro_rules! texts {
    ($($name:ident: $en:literal, $zh_hans:literal, $zh_hant:literal, $ja:literal;)*) => {
        $(pub const $name: Text = Text([$en, $zh_hans, $zh_hant, $ja]);)*

        #[cfg(feature = "selftest")]
        pub(crate) const TEXTS: &[Text] = &[$($name),*];
    };
}

/// Each one is a function that puts its arguments into the text.
macro_rules! formats {
    ($($name:ident($($arg:ident: $type:ty),*):
        $en:literal, $zh_hans:literal, $zh_hant:literal, $ja:literal;)*) => {
        $(
            #[must_use]
            pub fn $name($($arg: $type),*) -> Line {
                match language() {
                    Language::En => words!($en),
                    Language::ZhHans => words!($zh_hans),
                    Language::ZhHant => words!($zh_hant),
                    Language::Ja => words!($ja),
                }
            }
        )*

        #[cfg(feature = "selftest")]
        pub(crate) const FORMATS: &[[&str; Language::ALL.len()]] =
            &[$([$en, $zh_hans, $zh_hant, $ja]),*];
    };
}

pub const WIFI: Text = Text::name("Wi-Fi");
pub const TAILSCALE: Text = Text::name("Tailscale");
pub const PSRAM: Text = Text::name("PSRAM");

texts! {
    // What can be made.
    SERVER: "server", "服务器", "伺服器", "サーバー";
    SESSION: "session", "会话", "工作階段", "セッション";
    TAB: "tab", "标签页", "分頁", "タブ";
    PANE: "pane", "窗格", "窗格", "ペイン";
    NEW_SERVER: "New server", "新建服务器", "新增伺服器", "新しいサーバー";
    NEW: "New", "新建", "新增", "新規";

    // What keys do.
    BACK: "Back", "返回", "返回", "戻る";
    CHANGE: "Change", "更改", "變更", "変更";
    CHOOSE: "Choose", "选择", "選擇", "選択";
    CLEAR: "Clear", "清空", "清除", "消去";
    CHECK_KEY: "Check key", "核对密钥", "核對金鑰", "鍵を確認";
    CLOSE: "Close", "关闭", "關閉", "閉じる";
    CLOSE_IT: "Close it", "确认关闭", "確定關閉", "閉じる";
    CONNECT: "Connect", "连接", "連線", "接続";
    DELETE: "Delete", "删除", "刪除", "削除";
    DO_IT: "Do it", "执行", "執行", "実行";
    EDIT: "Edit", "编辑", "編輯", "編集";
    FIND: "Find", "查找", "尋找", "検索";
    FOLD: "Fold", "折叠", "收合", "折りたたむ";
    GO_ON_EDITING: "Go on editing", "继续编辑", "繼續編輯", "編集を続ける";
    JOIN: "Join", "加入", "加入", "接続";
    KEEP: "Keep", "保留", "保留", "やめる";
    HELP: "Help", "帮助", "說明", "ヘルプ";
    LEAVE: "Leave", "离开", "離開", "破棄";
    LOG_IN_AGAIN: "Log in again", "重新登录", "重新登入", "再ログイン";
    MOVE: "Move", "移动", "移動", "移動";
    NEXT: "Next", "下一项", "下一項", "次へ";
    OPEN: "Open", "打开", "開啟", "開く";
    REFRESH: "Refresh", "刷新", "重新整理", "更新";
    SAVE: "Save", "保存", "儲存", "保存";
    SCAN: "Scan", "扫描", "掃描", "スキャン";
    SCROLL: "Scroll", "滚动", "捲動", "スクロール";
    SHOW_ALL: "Show all", "显示全部", "顯示全部", "すべて表示";
    TRUST: "Trust it", "信任", "信任", "信頼する";
    TURN_OFF: "Turn off", "关闭", "關閉", "オフにする";
    TURN_ON: "Turn on", "开启", "開啟", "オンにする";
    UNFOLD: "Unfold", "展开", "展開", "展開";
    BACK_WHILE_IT_GOES_ON: "Back, which goes on", "返回，登录会继续", "返回，登入會繼續", "戻る（ログインは続行）";

    // Settings.
    SETTINGS: "Settings", "设置", "設定", "設定";
    SCREEN_AND_SOUND: "Screen and sound", "屏幕与声音", "螢幕與聲音", "画面と音";
    THEME: "Theme", "主题", "主題", "テーマ";
    DARK: "Dark", "深色", "深色", "ダーク";
    LIGHT: "Light", "浅色", "淺色", "ライト";
    TEXT_SIZE: "Text size", "文字大小", "文字大小", "文字サイズ";
    // Also for those who cannot read the current one.
    LANGUAGE: "Language", "语言 Language", "語言 Language", "言語 Language";
    INPUTS: "Input methods", "输入法", "輸入法", "入力方式";
    LANGUAGE_INFO: "You can change it later in the settings", "以后可以在设置中更改", "以後可以在設定中變更", "あとで設定から変更できます";
    SCREEN_LIGHT: "Screen light", "屏幕亮度", "螢幕亮度", "画面の明るさ";
    KEY_LIGHT: "Key light", "键盘背光", "鍵盤背光", "キーの明るさ";
    SOUND: "Sound", "声音", "聲音", "音";
    // 開 and 關 alone look the same in the smaller font.
    ON: "On", "开", "開啟", "オン";
    OFF: "Off", "关", "關閉", "オフ";
    DOWNLOAD: "Download", "下载", "下載", "ダウンロード";
    TO_DOWNLOAD: "to download", "未下载", "未下載", "未ダウンロード";
    TO_DOWNLOAD_AGAIN: "to download again", "需要重新下载", "需要重新下載", "再ダウンロードが必要";
    INPUTS_INFO: "Ctrl+Space goes through those that are on", "按 Ctrl+Space 切换已开启的输入法", "按 Ctrl+Space 切換已開啟的輸入法", "Ctrl+Space でオンの入力方式を切り替えます";
    DICTIONARY_NEEDS_CARD: "Its dictionary needs an SD card", "词库需要 SD 卡", "詞庫需要 SD 卡", "辞書には SD カードが必要です";
    NO_DICTIONARY: "No dictionary yet: S, Input methods", "还没有词库：在列表按 S，选“输入法”", "還沒有詞庫：在清單按 S，選「輸入法」", "辞書がありません：一覧で S、「入力方式」";
    CONNECTIONS: "Connections", "连接", "連線", "接続";
    SERVERS: "Servers", "服务器", "伺服器", "サーバー";
    ABOUT: "About", "关于", "關於", "情報";
    WHAT_KEYS_DO: "what they all do", "所有按键的作用", "所有按鍵的作用", "すべてのキーの説明";
    UPDATE: "Update", "更新", "更新", "アップデート";
    UPDATE_FROM: "from GitHub, over Wi-Fi", "通过 Wi-Fi 从 GitHub 获取", "透過 Wi-Fi 從 GitHub 取得", "Wi-Fi で GitHub から取得";
    VERSION: "Version", "版本", "版本", "バージョン";
    ADDRESS: "Address", "地址", "位址", "アドレス";
    SD_CARD: "SD card", "SD 卡", "SD 卡", "SD カード";
    SD_CARD_NONE: "none: settings are lost", "无：设置不会保留", "無：設定不會保留", "なし：設定は保存されません";

    // Wi-Fi.
    NETWORK: "Network", "网络", "網路", "ネットワーク";
    PASSWORD: "Password", "密码", "密碼", "パスワード";
    NETWORKS_NEARBY: "Networks nearby", "附近的网络", "附近的網路", "近くのネットワーク";
    NETWORK_CONNECTED: "connected", "已连接", "已連線", "接続中";
    NETWORK_SAVED: "saved", "已保存", "已儲存", "保存済み";
    SCANNING: "Scanning…", "正在扫描…", "正在掃描…", "スキャン中…";
    SCAN_AGAIN: "Scan again", "重新扫描", "重新掃描", "もう一度スキャン";
    NOT_CONNECTED: "Not connected", "未连接", "未連線", "未接続";
    NO_PASSWORD_INFO: "Leave it empty if the network has none", "如果网络没有密码，请留空", "如果網路沒有密碼，請留空", "パスワードがない場合は空のままにします";
    CHOOSE_A_NETWORK: "Choose a network, or type its name", "请选择网络，或输入其名称", "請選擇網路，或輸入其名稱", "ネットワークを選ぶか、名前を入力してください";
    PASSWORD_TOO_SHORT: "Passwords have at least 8 characters", "密码至少有 8 个字符", "密碼至少有 8 個字元", "パスワードは 8 文字以上です";
    NOTHING_WITHOUT_WIFI: "Nothing works without Wi-Fi yet: join a network", "没有 Wi-Fi 就无法使用：请先加入网络", "沒有 Wi-Fi 就無法使用：請先加入網路", "Wi-Fi が必要です。ネットワークに接続してください";
    CHOOSE_THE_NETWORK: "Choose the network to join", "请选择要加入的网络", "請選擇要加入的網路", "接続するネットワークを選んでください";
    STARTING_WIFI: "Starting Wi-Fi…", "正在启动 Wi-Fi…", "正在啟動 Wi-Fi…", "Wi-Fi を起動しています…";
    TRYING_ONCE_MORE: "Trying once more…", "正在重试…", "正在重試…", "もう一度試しています…";
    GETTING_AN_ADDRESS: "Getting an address…", "正在获取地址…", "正在取得位址…", "アドレスを取得しています…";

    // Servers.
    CONNECTED: "Connected", "已连接", "已連線", "接続済み";
    CONNECTING: "Connecting…", "正在连接…", "正在連線…", "接続中…";
    OFFLINE: "Offline", "离线", "離線", "オフライン";
    FAILED: "Failed", "失败", "失敗", "失敗";
    ADD_SERVER: "Add server", "添加服务器", "新增伺服器", "サーバーを追加";
    EDIT_SERVER: "Edit server", "编辑服务器", "編輯伺服器", "サーバーを編集";
    USER: "User", "用户", "使用者", "ユーザー";
    NAME: "Name", "名称", "名稱", "名前";
    RUNS: "Runs", "运行", "執行", "種類";
    OPTIONAL: "optional", "可选", "選填", "省略可";
    UNNAMED: "(unnamed)", "（未命名）", "（未命名）", "（名前なし）";
    SAVE_AND_CONNECT: "Save and connect", "保存并连接", "儲存並連線", "保存して接続";
    HOST_INFO: "IP or IP:port for SSH, ws://IP:port for Rex without it", "SSH 填 IP 或 IP:端口，不用 SSH 的 Rex 填 ws://IP:端口", "SSH 填 IP 或 IP:連接埠，不用 SSH 的 Rex 填 ws://IP:連接埠", "SSH は IP か IP:ポート、SSH なしの Rex は ws://IP:ポート";
    USER_INFO: "Your name on the server, for SSH", "您在服务器上的用户名，用于 SSH", "您在伺服器上的使用者名稱，用於 SSH", "サーバーでのユーザー名（SSH 用）";
    PASS_INFO: "Leave it empty to use /PICOTERM/SSH.KEY on the card", "留空则使用 SD 卡上的 /PICOTERM/SSH.KEY", "留空則使用 SD 卡上的 /PICOTERM/SSH.KEY", "空ならカードの /PICOTERM/SSH.KEY を使います";
    NAME_INFO: "What to call it in the list", "在列表中显示的名称", "在清單中顯示的名稱", "一覧に表示する名前";
    KIND_INFO: "Which program has the sessions", "由哪个程序管理会话", "由哪個程式管理工作階段", "セッションを管理するプログラム";
    LEAVE_WITHOUT_SAVING: "Leave without saving?", "不保存就离开吗？", "不儲存就離開嗎？", "保存せずに戻りますか？";
    ADDRESS_MISSING: "The address is missing", "缺少地址", "缺少位址", "アドレスがありません";
    ADDRESS_NOT_IP: "This has to be an IP address, such as 192.168.1.50", "必须是 IP 地址，例如 192.168.1.50", "必須是 IP 位址，例如 192.168.1.50", "192.168.1.50 のような IP アドレスが必要です";
    NO_PSRAM: "The PSRAM does not answer", "PSRAM 没有响应", "PSRAM 沒有回應", "PSRAM が応答しません";
    HERDR_NEEDS_SSH: "herdr-core needs SSH, not ws://", "herdr-core 需要 SSH，不能用 ws://", "herdr-core 需要 SSH，不能用 ws://", "herdr-core には ws:// ではなく SSH が必要です";
    SSH_NEEDS_USER: "SSH needs a user", "SSH 需要用户名", "SSH 需要使用者名稱", "SSH にはユーザー名が必要です";

    // List of panes.
    PANES: "Terminals", "终端", "終端機", "端末";
    AGENTS: "Agents", "智能体", "智慧體", "エージェント";
    AGENTS_WAITING: "Waiting for you", "等您处理", "等您處理", "対応待ち";
    AGENTS_WORKING: "Working", "工作中", "工作中", "作業中";
    AGENTS_IDLE: "Idle", "空闲", "閒置", "アイドル";
    AGENTS_SILENT: "Unknown", "状态未知", "狀態不明", "状態不明";
    NO_AGENTS: "No agent is running", "没有正在运行的智能体", "沒有正在執行的智慧體", "実行中のエージェントはありません";
    LOADING: "Loading…", "正在加载…", "正在載入…", "読み込み中…";
    NO_SESSIONS: "No sessions", "没有会话", "沒有工作階段", "セッションなし";
    NO_SESSION: "No session", "无会话", "無工作階段", "セッション外";
    NO_PANE_FOUND: "No pane has that in its name", "没有名称匹配的窗格", "沒有名稱相符的窗格", "名前が一致するペインはありません";
    NO_OTHER_PANE: "There is no other pane", "没有其他窗格", "沒有其他窗格", "ほかにペインはありません";
    NO_PANE_YET: "No pane was open yet", "还没有打开过窗格", "還沒有開啟過窗格", "まだペインを開いていません";
    READING_AGAIN: "Reading the list again…", "正在重新读取列表…", "正在重新讀取清單…", "一覧を読み直しています…";
    CLOSE_ONE_BY_ONE: "These are in no session: close them one by one", "这些不属于任何会话：请逐个关闭", "這些不屬於任何工作階段：請逐一關閉", "セッションに属していないため、一つずつ閉じてください";
    SELECT_TO_CLOSE: "Select a pane or a session to close", "请选择要关闭的窗格或会话", "請選擇要關閉的窗格或工作階段", "閉じるペインかセッションを選んでください";
    SELECT_TO_TAG: "Select a pane to give it this key", "请选择要打标签的窗格", "請選擇要加上標籤的窗格", "このキーを割り当てるペインを選んでください";
    STILL_CONNECTING: "Still connecting…", "仍在连接…", "仍在連線…", "まだ接続中です…";
    SERVERS_FULL: "There is no room for another server: delete one first", "服务器已达上限：请先删除一台", "伺服器已達上限：請先刪除一台", "これ以上サーバーを追加できません：先に削除してください";
    LOST_WITHOUT_CARD: "Without an SD card, this is lost when turned off", "没有 SD 卡，关机后此设置会丢失", "沒有 SD 卡，關機後此設定會遺失", "SD カードがないため、電源を切ると失われます";

    // Panes.
    NOTICE_PERMISSION: "Permission", "需要授权", "需要授權", "許可待ち";
    NOTICE_QUESTION: "Question", "有问题要问", "有問題要問", "質問があります";
    NOTICE_AUTH: "Auth", "需要认证", "需要驗證", "認証待ち";
    NOTICE_WAITING: "Waiting", "正在等待", "正在等待", "待機中";
    NOTICE_ERROR: "Error", "出错", "發生錯誤", "エラー";
    NOTICE_DONE: "Done", "完成", "完成", "完了";
    BAR_GO: "F5 Go", "F5 前往", "F5 前往", "F5 移動";
    BAR_BACK: "Esc Back", "Esc 返回", "Esc 返回", "Esc 戻る";
    HISTORY: "History", "历史", "歷史", "履歴";
    HISTORY_KEYS: "↑↓ PgUp PgDn  Esc Live", "↑↓ PgUp PgDn  Esc 实时", "↑↓ PgUp PgDn  Esc 即時", "↑↓ PgUp PgDn  Esc 最新";
    FOREIGN_SIZE: "Another client set the size. Any key takes it back", "尺寸被其他客户端占用，按任意键取回", "尺寸被其他用戶端佔用，按任意鍵取回", "他のクライアントがサイズを変更。何かキーで戻します";
    LOST_CONNECTION: "Lost the connection", "连接已断开", "連線已中斷", "接続が切れました";
    CLOSED: "Closed", "已关闭", "已關閉", "閉じられました";
    NO_ANSWER: "No answer", "没有响应", "沒有回應", "応答がありません";
    SCREEN_TOO_LARGE: "Its screen is too large", "屏幕内容过大", "螢幕內容過大", "画面が大きすぎます";
    SCREEN_DAMAGED: "Its screen came damaged", "收到的屏幕内容已损坏", "收到的螢幕內容已損壞", "受信した画面が壊れています";

    // Update.
    LOOKING_FOR_UPDATE: "Looking for a new version on GitHub…", "正在 GitHub 上查找新版本…", "正在 GitHub 上尋找新版本…", "GitHub で新しいバージョンを探しています…";
    NO_RELEASE: "There is nothing to download yet", "还没有可下载的文件", "還沒有可下載的檔案", "ダウンロードできるファイルがまだありません";
    GITHUB_NO_ADDRESS: "Cannot find GitHub (DNS)", "找不到 GitHub 的地址（DNS）", "找不到 GitHub 的位址（DNS）", "GitHub のアドレスが不明です（DNS）";
    GITHUB_NO_ANSWER: "GitHub does not answer", "GitHub 没有响应", "GitHub 沒有回應", "GitHub が応答しません";
    GITHUB_UNEXPECTED: "GitHub answers, but not as expected", "GitHub 有响应，但内容不符合预期", "GitHub 有回應，但內容不符預期", "GitHub の応答が想定と異なります";
    NOT_TRUSTED: "The certificate of GitHub is not trusted. Update over USB", "GitHub 的证书不受信任，请通过 USB 更新", "GitHub 的憑證不受信任，請透過 USB 更新", "GitHub の証明書を信頼できません。USB で更新してください";
    NOT_UF2: "This is not a UF2 file", "这不是 UF2 文件", "這不是 UF2 檔案", "UF2 ファイルではありません";
    OTHER_CHIP: "This is not for the Pico 2 W", "此文件不适用于 Pico 2 W", "此檔案不適用於 Pico 2 W", "Pico 2 W 用ではありません";
    FILE_DAMAGED: "The file is damaged", "文件已损坏", "檔案已損壞", "ファイルが壊れています";
    FILE_INCOMPLETE: "Only a part of the file came", "只收到了文件的一部分", "只收到了檔案的一部分", "ファイルの一部しか届きませんでした";
    OTHER_FIRMWARE: "This is not PICO TERM, or too old to update itself", "这不是 PICO TERM，或版本太旧，不支持自我更新", "這不是 PICO TERM，或版本太舊，不支援自我更新", "PICO TERM ではないか、自己更新に未対応の旧版です";
    OTHER_DICTIONARY: "It is for another version of PICO TERM: update that", "词库适用于其他版本，请先更新 PICO TERM", "詞庫適用於其他版本，請先更新 PICO TERM", "別のバージョン用の辞書です。PICO TERM を更新してください";
    CARD_FAILED: "The SD card is full, or cannot be written", "SD 卡已满或无法写入", "SD 卡已滿或無法寫入", "SD カードがいっぱいか、書き込めません";
    GETTING_DICTIONARY: "Getting the dictionary…", "正在下载词库…", "正在下載詞庫…", "辞書をダウンロードしています…";
    PSRAM_UNRELIABLE: "The PSRAM does not keep what is written to it", "PSRAM 无法正确保存写入的内容", "PSRAM 無法正確保存寫入的內容", "PSRAM が書き込んだ内容を保持しません";
    DO_NOT_SWITCH_OFF: "Do not switch it off", "请勿关闭电源", "請勿關閉電源", "電源を切らないでください";
    ANY_KEY: "Any key: go on", "按任意键继续", "按任意鍵繼續", "何かキーを押すと続行";
    ESC_STOP: "Esc: stop", "Esc：停止", "Esc：停止", "Esc：中止";
    ESC_NOT_NOW: "Esc: not now", "Esc：暂不安装", "Esc：暫不安裝", "Esc：後で";
    PLUG_IT_IN: "The battery is low: plug it in first", "电量不足：请先接通电源", "電量不足：請先接上電源", "電池残量不足：先に充電してください";
    NEEDS_PSRAM: "This needs the PSRAM, which does not answer", "需要 PSRAM，但它没有响应", "需要 PSRAM，但它沒有回應", "必要な PSRAM が応答しません";
    UPDATE_STOPPED: "Stopped. Nothing was changed", "已停止，未作任何更改", "已停止，未作任何變更", "中止しました。何も変更していません";
    CONNECTION_WAS_LOST: "The connection was lost", "连接已中断", "連線已中斷", "接続が切れました";
    SERVER_STOPPED_SENDING: "The server stopped sending", "服务器停止了发送", "伺服器停止了傳送", "サーバーからの送信が止まりました";

    // Tailscale.
    TS_LOG_IN: "Log in", "请登录", "請登入", "ログインしてください";
    TS_WAITING_FOR_APPROVAL: "Waiting for approval", "等待批准", "等待核准", "承認待ち";
    TS_TRY_AGAIN: "Try again", "重试", "重試", "再試行";
    TS_REFRESH_DEVICES: "Refresh devices", "刷新设备列表", "重新整理裝置清單", "デバイス一覧を更新";
    TS_NEW_LOGIN: "Log in as a new device", "作为新设备登录", "以新裝置登入", "新しいデバイスとしてログイン";
    TS_DEVICES: "Devices", "设备", "裝置", "デバイス";
    TS_NONE_YET: "None yet", "暂无", "尚無", "まだありません";
    TS_FORGET: "Forget the login of this device?", "要清除此设备的登录信息吗？", "要清除此裝置的登入資訊嗎？", "このデバイスのログイン情報を消去しますか？";
    TS_INFO: "Reaches your servers from anywhere, as 100.x.y.z", "随处都能以 100.x.y.z 连接您的服务器", "隨處都能以 100.x.y.z 連線您的伺服器", "どこからでも 100.x.y.z でサーバーに接続できます";
    TS_ADMIN: "An administrator has to approve this device", "需要管理员批准此设备", "需要管理員核准此裝置", "管理者がこのデバイスを承認する必要があります";
    TS_DEVICE_INFO: "Enter makes a server of it", "按 Enter 将其添加为服务器", "按 Enter 將其新增為伺服器", "Enter でサーバーとして追加します";
    TS_SCAN_THIS: "Scan this to approve the device", "扫描二维码以批准此设备", "掃描 QR 碼以核准此裝置", "スキャンしてデバイスを承認してください";
    TS_NOT_IN_NETWORK: "this device is not in your network", "此设备不在您的网络中", "此裝置不在您的網路中", "このデバイスはネットワーク内にありません";
    TS_REFUSED: "connection refused", "连接被拒绝", "連線遭拒", "接続が拒否されました";
    TS_NO_ANSWER: "no answer from this device", "此设备没有响应", "此裝置沒有回應", "このデバイスから応答がありません";
    TS_LOG_IN_FIRST: "log in first: press S, choose Tailscale", "请先登录：按 S，选择 Tailscale", "請先登入：按 S，選擇 Tailscale", "先にログイン：S を押して Tailscale を選択";
    TS_NOT_LOGGED_IN: "Not logged in. Choose 'Try again' to log in", "尚未登录，选择“重试”即可登录", "尚未登入，選擇「重試」即可登入", "未ログイン。「再試行」でログインできます";
    TS_NOT_APPROVED: "not approved yet", "尚未获得批准", "尚未獲得核准", "まだ承認されていません";
    TS_NO_CONTROL: "cannot reach its server", "无法连接到它的服务器", "無法連線到它的伺服器", "Tailscale のサーバーに接続できません";
    TS_WAITING_FOR_WIFI: "Waiting for Wi-Fi…", "正在等待 Wi-Fi…", "正在等待 Wi-Fi…", "Wi-Fi を待っています…";
    TS_SETTING_CLOCK: "Setting the clock…", "正在校准时钟…", "正在校正時鐘…", "時計を合わせています…";
    TS_CONNECTING: "Connecting…", "正在连接…", "正在連線…", "接続中…";
    TS_READING_DEVICES: "Reading the devices…", "正在读取设备列表…", "正在讀取裝置清單…", "デバイスを読み込んでいます…";
    TS_LOGIN_DAMAGED: "the saved login is damaged, log in as a new device", "保存的登录信息已损坏，请作为新设备登录", "儲存的登入資訊已損壞，請以新裝置登入", "ログイン情報が破損。新デバイスとしてログインを";
    TS_STOPPED: "stopped", "已停止", "已停止", "停止しました";
    TS_NO_CARD: "No SD card: power off forgets this login", "没有 SD 卡：关机后需要重新登录", "沒有 SD 卡：關機後需要重新登入", "SD カードなし：電源を切るとログインが消えます";
    TS_PORT_IN_USE: "its port is in use", "它的端口已被占用", "它的連接埠已被占用", "ポートが使用中です";
    TS_NO_CLOCK_PORT: "no port for the clock", "没有可用于校时的端口", "沒有可用於校時的連接埠", "時刻取得用のポートがありません";
    TS_NO_TIME_ADDRESS: "no address for a time server (DNS)", "找不到时间服务器的地址（DNS）", "找不到時間伺服器的位址（DNS）", "時刻サーバーのアドレスが不明です（DNS）";
    TS_NO_TIME_ANSWER: "no time server answered", "没有时间服务器响应", "沒有時間伺服器回應", "時刻サーバーが応答しません";
    TS_CANNOT_WRITE: "cannot write to the SD card", "无法写入 SD 卡", "無法寫入 SD 卡", "SD カードに書き込めません";
    TS_CANNOT_SAVE: "cannot save the identity", "无法保存身份信息", "無法儲存身分資訊", "デバイス情報を保存できません";

    // Why a server cannot be reached.
    SERVER_GONE: "This server is gone", "此服务器已不存在", "此伺服器已不存在", "このサーバーはもうありません";
    SERVER_NO_ADDRESS: "This server has no address", "此服务器没有地址", "此伺服器沒有位址", "このサーバーにはアドレスがありません";
    TCP_TIMEOUT: "No answer. Is it on, and is this its address?", "没有响应。它开机了吗？地址对吗？", "沒有回應。它開機了嗎？位址對嗎？", "応答なし。電源とアドレスを確認してください";
    TCP_REFUSED: "It does not take SSH connections", "它不接受 SSH 连接", "它不接受 SSH 連線", "SSH 接続を受け付けていません";
    IS_IT_YOURS: "Is this your server?", "这是您的服务器吗？", "這是您的伺服器嗎？", "このサーバーで間違いありませんか？";
    KEY_IS: "It is new here, and shows this key:", "首次连接，它出示的密钥是：", "首次連線，它出示的金鑰是：", "初めての接続です。提示された鍵：";
    KEY_COMPARE: "On the server, this command shows the right one:", "在服务器上运行此命令可查看正确的密钥：", "在伺服器上執行此命令可查看正確的金鑰：", "正しい鍵はサーバーで次のコマンドを実行すると表示されます：";
    KEY_DIFFERS: "If they differ, somebody else answers in its place", "如果两者不同，说明有人在冒充它", "如果兩者不同，表示有人在冒充它", "異なる場合は、別の誰かがなりすましています";
    KEY_CHANGED: "Not the key it had! If that is right, delete and add it again", "密钥与之前不同！若确属正常，请删除后重新添加", "金鑰與之前不同！若確屬正常，請刪除後重新新增", "鍵が以前と違います！正当な変更なら削除して追加し直してください";
    KEY_UNREADABLE: "SSH.KEY on the SD card is not an OpenSSH key", "SD 卡上的 SSH.KEY 不是 OpenSSH 密钥", "SD 卡上的 SSH.KEY 不是 OpenSSH 金鑰", "SD カードの SSH.KEY は OpenSSH の鍵ではありません";
    NO_CREDENTIALS: "Needs a password, or SSH.KEY on the SD card", "需要密码，或 SD 卡上的 SSH.KEY", "需要密碼，或 SD 卡上的 SSH.KEY", "パスワードか SD カードの SSH.KEY が必要です";
    NO_CREDENTIALS_NO_CARD: "Needs a password: there is no SD card with a key", "需要密码：没有存有密钥的 SD 卡", "需要密碼：沒有存有金鑰的 SD 卡", "パスワードが必要です（鍵の入った SD カードなし）";
    AUTH_REJECTED: "SSH did not take the user, password or key", "SSH 不接受此用户名、密码或密钥", "SSH 不接受此使用者名稱、密碼或金鑰", "SSH のユーザー名、パスワード、鍵のどれかが違います";
    CHANNEL_TIMEOUT: "SSH works, but nothing starts there", "SSH 正常，但那边没有程序启动", "SSH 正常，但那邊沒有程式啟動", "SSH は接続できましたが、何も起動しません";
    CHANNEL_FAILED: "SSH works, but rex cannot be started there", "SSH 正常，但无法在那边启动 rex", "SSH 正常，但無法在那邊啟動 rex", "SSH は接続できましたが、rex を起動できません";
    REX_NO_ANSWER: "SSH works, but rex does not answer", "SSH 正常，但 rex 没有响应", "SSH 正常，但 rex 沒有回應", "SSH は接続できましたが、rex が応答しません";
    REX_NOT_RUNNING: "SSH works, but rex is not running there", "SSH 正常，但那边没有运行 rex", "SSH 正常，但那邊沒有執行 rex", "SSH は接続できましたが、rex が動いていません";
    REX_UNEXPECTED: "Rex answers, but not as expected", "Rex 有响应，但内容不符合预期", "Rex 有回應，但內容不符預期", "Rex の応答が想定と異なります";
    NOT_ENOUGH_MEMORY: "Not enough memory", "内存不足", "記憶體不足", "メモリが足りません";
    CONTROL_DAMAGED: "Control stream damaged", "控制数据流已损坏", "控制資料流已損壞", "制御ストリームが壊れています";
    CONTROL_CLOSED: "Control WS closed", "控制连接已关闭", "控制連線已關閉", "制御用の接続が閉じられました";
    CONTROL_LOST: "Control stream lost", "控制连接已丢失", "控制連線已遺失", "制御用の接続が切れました";
    CONNECTION_LOST: "Connection lost", "连接已断开", "連線已中斷", "接続が切れました";
    BAD_WS_HOST: "Bad WS Host (use ws://IP:port)", "WS 地址无效（应为 ws://IP:端口）", "WS 位址無效（應為 ws://IP:連接埠）", "WS のアドレスが不正です（ws://IP:ポート）";
    BAD_SSH_HOST: "Bad SSH Host (use IP or IP:port)", "SSH 地址无效（应为 IP 或 IP:端口）", "SSH 位址無效（應為 IP 或 IP:連接埠）", "SSH のアドレスが不正です（IP か IP:ポート）";
    SSH_NO_MEMORY: "SSH: OOM alloc buffers", "SSH：内存不足", "SSH：記憶體不足", "SSH：メモリが足りません";
    WS_BAD_ADDRESS: "WS: bad IPv4/port", "WS：IPv4 地址或端口无效", "WS：IPv4 位址或連接埠無效", "WS：IPv4 アドレスかポートが不正です";
    WS_REFUSED: "WS: TCP connect refused", "WS：TCP 连接被拒绝", "WS：TCP 連線遭拒", "WS：TCP 接続が拒否されました";
    WS_CONNECT_TIMEOUT: "WS: TCP connect timeout", "WS：TCP 连接超时", "WS：TCP 連線逾時", "WS：TCP 接続がタイムアウトしました";
    WS_HANDSHAKE: "WS: HTTP 101 handshake failed", "WS：HTTP 101 握手失败", "WS：HTTP 101 交握失敗", "WS：HTTP 101 ハンドシェイクに失敗しました";
    WS_HANDSHAKE_TIMEOUT: "WS: HTTP 101 handshake timeout", "WS：HTTP 101 握手超时", "WS：HTTP 101 交握逾時", "WS：HTTP 101 ハンドシェイクがタイムアウトしました";
    WS_IO: "WS: network I/O error", "WS：网络读写错误", "WS：網路讀寫錯誤", "WS：ネットワーク I/O エラー";
    WS_PROTOCOL: "WS: frame protocol error", "WS：帧协议错误", "WS：訊框協定錯誤", "WS：フレームのプロトコルエラー";
    WS_TIMEOUT: "WS: read/write timeout", "WS：读写超时", "WS：讀寫逾時", "WS：読み書きがタイムアウトしました";
    HC_NO_ANSWER: "hc: no answer", "hc：没有响应", "hc：沒有回應", "hc：応答がありません";
    HC_DROPPED: "hc: connection dropped", "hc：连接已断开", "hc：連線已中斷", "hc：接続が切れました";
    HC_VERSION: "hc: unsupported version", "hc：不支持的版本", "hc：不支援的版本", "hc：対応していないバージョンです";
    HC_FAILED: "hc connect failed (is hc there?)", "hc connect 失败（那边有 hc 吗？）", "hc connect 失敗（那邊有 hc 嗎？）", "hc connect に失敗しました（hc はありますか？）";
    HC_NO_EVENTS: "hc: no events", "hc：无法接收事件", "hc：無法接收事件", "hc：イベントを受け取れません";

    // The page with the keys, which has room for 43 cells.
    KEYS_LIST: "List of panes", "窗格列表", "窗格清單", "ペイン一覧";
    KEYS_AGENTS: "Agents, by what they are doing", "按状态分组的智能体列表", "依狀態分組的智慧體清單", "状態別のエージェント一覧";
    KEYS_OPEN: "Open the pane, connect, fold or unfold", "打开窗格、连接、折叠或展开", "開啟窗格、連線、收合或展開", "ペインを開く、接続、折りたたみと展開";
    KEYS_TAG: "Tag the pane with that key, or untag it", "用该键给窗格打标签，再按取消", "用該鍵為窗格加上標籤，再按取消", "ペインにそのキーを割り当て、または解除";
    KEYS_LAST: "Back to the last pane", "回到上一个窗格", "回到上一個窗格", "直前のペインに戻る";
    KEYS_FOLD: "Fold and unfold", "折叠和展开", "收合和展開", "折りたたみと展開";
    KEYS_PAGE: "Page up and down (Shift+↑ Shift+↓)", "上下翻页（Shift+↑ Shift+↓）", "上下翻頁（Shift+↑ Shift+↓）", "ページ移動（Shift+↑ Shift+↓）";
    KEYS_FIND: "Find a pane by name, tab, session or server", "按名称、标签页、会话或服务器查找窗格", "依名稱、分頁、工作階段或伺服器尋找窗格", "名前、タブ、セッション、サーバーで検索";
    KEYS_NEW: "New session, tab or pane in the selected row", "在所选项中新建会话、标签页或窗格", "在所選項目中新增工作階段、分頁或窗格", "選択中の項目にセッション、タブ、ペインを追加";
    KEYS_CLOSE: "Close the pane or the session", "关闭窗格或会话", "關閉窗格或工作階段", "ペインかセッションを閉じる";
    KEYS_READ_AGAIN: "Read the list again", "重新读取列表", "重新讀取清單", "一覧を読み直す";
    KEYS_IN_PANE: "In a pane", "在窗格中", "在窗格中", "ペイン内";
    KEYS_BEFORE: "Previous pane", "上一个窗格", "上一個窗格", "前のペイン";
    KEYS_AFTER: "Next pane", "下一个窗格", "下一個窗格", "次のペイン";
    KEYS_SWITCH: "Switch to the pane with that tag", "跳转到有该标签的窗格", "跳到有該標籤的窗格", "そのキーを割り当てたペインに切り替える";
    KEYS_NEWS: "To a waiting pane, or between the last two", "前往等待中的窗格，或在最近两个窗格之间切换", "前往等待中的窗格，或在最近兩個窗格之間切換", "待機中のペインへ、または直近の2つを切り替え";
    KEYS_SCROLL: "Scroll back; Esc returns", "回看历史，Esc 返回", "回看歷史，Esc 返回", "履歴を表示、Esc で戻る";
    KEYS_IME: "Next input method, and then none", "切换到下一种输入法，最后关闭", "切換到下一種輸入法，最後關閉", "次の入力方式に切り替え、最後はオフ";
    KEYS_FOR_PROGRAM: "For the program in it", "发送给其中的程序", "傳送給其中的程式", "中のプログラム向け";
    KEYS_F1_F10: "F1 to F10", "F1 至 F10", "F1 至 F10", "F1 から F10";
    KEYS_ANYWHERE: "Everywhere", "任何页面", "任何頁面", "どの画面でも";
    KEYS_STANDBY: "Lights off and on; stays connected", "熄灭或点亮，保持连接", "熄滅或點亮，保持連線", "消灯と点灯、接続は維持";
}

formats! {
    // The `s` is that of the English plural.
    sessions(count: usize, s: &str): "{count} session{s}", "{count} 个会话", "{count} 個工作階段", "{count} セッション";
    tabs(count: usize, s: &str): "{count} tab{s}", "{count} 个标签页", "{count} 個分頁", "{count} タブ";
    not_shown(count: usize): "{count} more not shown", "还有 {count} 个未显示", "還有 {count} 個未顯示", "ほか {count} 件は非表示";
    panes(count: usize, s: &str): "{count} pane{s}", "{count} 个窗格", "{count} 個窗格", "{count} ペイン";
    via(server: &str): "via {server}", "经由 {server}", "經由 {server}", "{server} 経由";

    starting(what: Text): "Starting a new {what}…", "正在新建{what}…", "正在新增{what}…", "新しい{what}を開始しています…";
    could_not_start(what: Text): "Could not start a new {what}", "无法新建{what}", "無法新增{what}", "新しい{what}を開始できませんでした";
    opening(name: &str): "Opening {name}…", "正在打开 {name}…", "正在開啟 {name}…", "{name} を開いています…";
    could_not_open(name: &str): "Could not open {name}", "无法打开 {name}", "無法開啟 {name}", "{name} を開けませんでした";
    closing(name: &str): "Closing {name}…", "正在关闭 {name}…", "正在關閉 {name}…", "{name} を閉じています…";
    closed(name: &str): "Closed {name}", "已关闭 {name}", "已關閉 {name}", "{name} を閉じました";
    could_not_close(name: &str): "Could not close {name}", "无法关闭 {name}", "無法關閉 {name}", "{name} を閉じられませんでした";
    ask_close_pane(name: &str): "Close {name}? What runs in it ends", "关闭 {name}？其中运行的程序会结束", "關閉 {name}？其中執行的程式會結束", "{name} を閉じますか？実行中のものは終了します";
    ask_close_session(name: &str): "Close session {name}? All that runs in it ends", "关闭会话 {name}？其中运行的程序都会结束", "關閉工作階段 {name}？其中執行的程式都會結束", "セッション {name} を閉じますか？すべて終了します";
    ask_delete(name: &str): "Delete {name}? What runs there goes on", "删除 {name}？那边运行的程序不受影响", "刪除 {name}？那邊執行的程式不受影響", "{name} を削除しますか？実行中のものは続きます";
    deleted(name: &str): "Deleted {name}", "已删除 {name}", "已刪除 {name}", "{name} を削除しました";
    find(query: &str): "Find: {query}_", "查找：{query}_", "尋找：{query}_", "検索：{query}_";
    no_pane_for(key: u8): "There is no pane for F{key}", "F{key} 没有对应的窗格", "F{key} 沒有對應的窗格", "F{key} のペインはありません";
    tagged(key: u8, name: &str): "F{key} is now {name}", "F{key} 现在是 {name}", "F{key} 現在是 {name}", "F{key} を {name} に割り当てました";
    untagged(key: u8): "F{key} is free again", "已取消 F{key} 标签", "已取消 F{key} 標籤", "F{key} の割り当てを解除しました";
    battery_low(percent: u8): "The battery is low: {percent}%", "电量不足：{percent}%", "電量不足：{percent}%", "電池残量が少なくなっています：{percent}%";
    history_loading(percent: usize): "Loading {percent}%", "正在加载 {percent}%", "正在載入 {percent}%", "読み込み中 {percent}%";
    cannot_show(error: &str): "Its screen cannot be shown: {error}", "无法显示屏幕内容：{error}", "無法顯示螢幕內容：{error}", "画面を表示できません：{error}";

    text_size(size: &str, cols: u16, rows: u16): "Text size: {size} ({cols}×{rows})", "文字大小：{size}（{cols}×{rows}）", "文字大小：{size}（{cols}×{rows}）", "文字サイズ：{size}（{cols}×{rows}）";
    theme(name: Text): "Theme: {name}", "主题：{name}", "主題：{name}", "テーマ：{name}";
    theme_syncing(name: Text): "Theme: {name}, telling the servers…", "主题：{name}，正在通知服务器…", "主題：{name}，正在通知伺服器…", "テーマ：{name}、サーバーに通知しています…";
    theme_panes(name: Text, panes: usize): "Theme: {name}, also in {panes} panes", "主题：{name}，已同步到 {panes} 个窗格", "主題：{name}，已同步到 {panes} 個窗格", "テーマ：{name}、{panes} ペインにも適用";
    theme_panes_apps(name: Text, panes: usize, apps: usize): "Theme: {name}, also in {panes} panes and {apps} apps", "主题：{name}，已同步到 {panes} 个窗格和 {apps} 个应用", "主題：{name}，已同步到 {panes} 個窗格和 {apps} 個應用程式", "テーマ：{name}、{panes} ペインと {apps} アプリにも適用";

    joining(ssid: &str): "Joining {ssid}…", "正在加入 {ssid}…", "正在加入 {ssid}…", "{ssid} に接続しています…";
    not_in_reach(ssid: &str): "{ssid} is not in reach", "{ssid} 不在范围内", "{ssid} 不在範圍內", "{ssid} が見つかりません";
    password_refused(ssid: &str): "{ssid} did not take the password", "{ssid} 不接受此密码", "{ssid} 不接受此密碼", "{ssid} のパスワードが違います";
    join_refused(ssid: &str): "{ssid} did not let us in", "{ssid} 拒绝了连接", "{ssid} 拒絕了連線", "{ssid} に接続を拒否されました";
    join_timeout(ssid: &str): "{ssid} did not answer", "{ssid} 没有响应", "{ssid} 沒有回應", "{ssid} が応答しません";
    no_address(ssid: &str): "{ssid} gave us no address", "{ssid} 没有分配地址", "{ssid} 沒有分配位址", "{ssid} からアドレスを取得できませんでした";

    installing(version: &str): "Installing {version}…", "正在安装 {version}…", "正在安裝 {version}…", "{version} をインストールしています…";
    getting(version: &str): "Getting {version}…", "正在获取 {version}…", "正在取得 {version}…", "{version} を取得しています…";
    github_answers(status: u16): "GitHub answers with error {status}", "GitHub 返回错误 {status}", "GitHub 傳回錯誤 {status}", "GitHub がエラー {status} を返しました";
    progress(done: usize, total: usize): "{done} of {total} KB", "{done} / {total} KB", "{done} / {total} KB", "{done} / {total} KB";
    downloaded(all: u64, card: u64): "Downloaded in {all} s, {card} s of them for the SD card", "下载用时 {all} 秒，其中写卡 {card} 秒", "下載用時 {all} 秒，其中寫卡 {card} 秒", "{all} 秒で取得、うち SD カードに {card} 秒";
    runs_already(version: &str): "{version} is what runs already", "当前运行的就是 {version}", "目前執行的就是 {version}", "{version} はすでに動作中です";
    ask_install(new: &str, old: &str): "Install {new} over {old}?", "用 {new} 替换 {old}？", "用 {new} 取代 {old}？", "{old} を {new} に更新しますか？";
    enter_installs(kb: usize): "Enter: install, {kb} KB are new", "Enter：安装，更新 {kb} KB", "Enter：安裝，更新 {kb} KB", "Enter：インストール（{kb} KB 更新）";

    ssh_too_long(stage: &str): "SSH took too long ({stage})", "SSH 超时（{stage}）", "SSH 逾時（{stage}）", "SSH がタイムアウトしました（{stage}）";
    machine_login(machine: &str): "Run on the server: hc machine login {machine}", "请在服务器上运行：hc machine login {machine}", "請在伺服器上執行：hc machine login {machine}", "サーバーで実行：hc machine login {machine}";
    ts_failed(error: &str): "Cannot connect: {error}", "无法连接：{error}", "無法連線：{error}", "接続できません：{error}";
    ts_cannot_refresh(error: &str): "Cannot refresh: {error}", "无法刷新：{error}", "無法重新整理：{error}", "更新できません：{error}";
    ts_trying_again(error: &str): "Trying again: {error}", "正在重试：{error}", "正在重試：{error}", "再試行中：{error}";
}
