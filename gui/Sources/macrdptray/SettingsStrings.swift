// User-facing text for the settings sections and About panel. Configuration
// keys, client data, device names and protocol identifiers stay unchanged.
enum SettingsStrings {
    static let entries: [String: Translation] = [
        // Connection
        "Network": Translation("网络", "網路", "ネットワーク"),
        "Allow connections from the network": Translation("允许通过网络连接", "允許透過網路連線", "ネットワーク経由の接続を許可"),
        "Allow connections from the network?": Translation(
            "允许其他设备通过网络连接吗？",
            "允許其他裝置透過網路連線嗎？",
            "ネットワーク経由の接続を許可しますか？"),
        "macrdp will listen on all interfaces (0.0.0.0), so other devices on your network can connect. Access still requires TLS and your macOS account password — enable only on a network you trust.": Translation(
            "macrdp 将在所有网络接口（0.0.0.0）上监听，同一网络中的其他设备都可尝试连接。连接仍需 TLS 和你的 macOS 账户密码。请仅在可信网络上开启。",
            "macrdp 會監聽所有網路介面（0.0.0.0），同一網路中的其他裝置都可嘗試連線。連線仍需 TLS 和你的 macOS 帳號密碼。請只在可信任的網路上開啟。",
            "macrdp はすべてのネットワークインターフェイス（0.0.0.0）で接続を待ち受け、同じネットワーク上のほかのデバイスからも接続できるようになります。接続には引き続き TLS と macOS のアカウントパスワードが必要です。信頼できるネットワークでのみ有効にしてください。"),
        "Allow": Translation("允许", "允許", "許可"),
        "Listening on": Translation("监听地址", "監聽位址", "待ち受けアドレス"),
        "Off = loopback only (127.0.0.1), reachable from this Mac only.": Translation(
            "关闭时仅监听本机回环地址（127.0.0.1），只有这台 Mac 能连接。",
            "關閉時僅監聽本機回送位址（127.0.0.1），只有這台 Mac 能連線。",
            "オフの場合はループバック（127.0.0.1）のみで待ち受けるため、この Mac からしか接続できません。"),
        "Report connection quality to the client": Translation(
            "向客户端报告连接质量",
            "向用戶端回報連線品質",
            "接続品質をクライアントに通知"),
        "Measures round-trip time and bandwidth (a short burst at login, then small probes) and reports them to clients that show connection quality, such as mstsc and Windows App. Without it they can warn “Your network might be slow” on a fast network.": Translation(
            "登录时短暂测速，随后用少量数据测量往返延迟和带宽，并将结果发送给 mstsc、Windows App 等客户端。关闭后，客户端可能在网络流畅时仍提示网速慢。",
            "登入時短暫測速，接著用少量資料測量往返延遲和頻寬，並將結果傳給 mstsc、Windows App 等用戶端。關閉後，即使網路順暢，用戶端仍可能提示網速過慢。",
            "ログイン時に短時間の通信を行い、その後は少量のデータで往復時間と帯域幅を測定し、mstsc や Windows App などに通知します。オフにすると、高速な回線でも速度低下の警告が出ることがあります。"),
        "Account": Translation("账户", "帳號", "アカウント"),
        "Change Account Password…": Translation("更改已存的账户密码…", "更改已儲存的帳號密碼…", "保存したパスワードを変更…"),
        "Set Account Password…": Translation("设置账户密码…", "設定帳號密碼…", "パスワードを設定…"),
        "Your password is stored in the login Keychain. RDP clients sign in with your Mac account.": Translation(
            "密码保存在登录钥匙串中。RDP 客户端使用你的 Mac 账户登录。",
            "密碼儲存在登入鑰匙圈中。RDP 用戶端使用你的 Mac 帳號登入。",
            "パスワードはログインキーチェーンに保存されます。RDP クライアントは Mac のアカウントでログインします。"),
        "Quick setup": Translation("快速设置", "快速設定", "クイック設定"),
        "Set Up Remote Desktop preset": Translation("载入远程桌面预设", "載入遠端桌面預設", "リモートデスクトップのプリセットを読み込む"),
        "Enable a headless virtual display, detach the physical screen and turn on H.264 and the app switcher. Review Display and Media, then click Apply.": Translation(
            "预设会启用虚拟屏、断开本机屏幕，并开启 H.264 和应用切换浮层。请先检查“显示”和“媒体”，再点“应用”。",
            "預設會啟用虛擬顯示器、中斷本機螢幕，並開啟 H.264 和 App 切換浮層。請先檢查「顯示器」和「媒體」，再按「套用」。",
            "仮想ディスプレイを作成し、Mac の画面を切り離して、H.264 とアプリ切り替え表示を有効にします。「ディスプレイ」と「メディア」の設定を確認してから「適用」をクリックしてください。"),

        // Media
        "H.264 video (EGFX / AVC420)": Translation(
            "H.264 视频（EGFX / AVC420）",
            "H.264 影片（EGFX / AVC420）",
            "H.264 ビデオ（EGFX / AVC420）"),
        "H.264 uses less bandwidth than legacy bitmaps. Clients without an H.264 decoder fall back automatically.": Translation(
            "H.264 比传统位图占用的带宽更少。不支持 H.264 解码的客户端会自动改用位图。",
            "H.264 比傳統點陣圖耗用更少頻寬。不支援 H.264 解碼的用戶端會自動改用點陣圖。",
            "H.264 は従来のビットマップよりも使用する帯域が少なくなります。H.264 をデコードできないクライアントでは自動的にビットマップに切り替わります。"),
        "Ceiling %@ Mbps": Translation(
            "上限 %@ Mbps",
            "上限 %@ Mbps",
            "上限 %@ Mbps"),
        "Adaptive bitrate lowers the H.264 bitrate under congestion and raises it back to the ceiling as the network clears.": Translation(
            "启用自适应码率后，网络拥塞时会降低 H.264 码率，网络恢复时会逐步升回上限。",
            "開啟自動調整位元率後，網路壅塞時會降低 H.264 位元率，網路恢復時會逐步升回上限。",
            "自動調整を有効にすると、回線の混雑時に H.264 のビットレートが下がり、混雑が解消すると上限まで戻ります。"),
        "Bitrate": Translation("码率", "位元率", "ビットレート"),
        "Adaptive bitrate (lower under congestion)": Translation(
            "自适应码率（拥塞时降低）",
            "自動調整位元率（壅塞時降低）",
            "混雑時にビットレートを自動で下げる"),
        "HiDPI capture (Retina pixels)": Translation(
            "HiDPI 采集（视网膜分辨率）",
            "HiDPI 擷取（Retina 解析度）",
            "HiDPI キャプチャ（Retina 解像度）"),
        "Capture the main screen at Retina resolution for a sharper picture with about 4 times as many pixels. Use H.264 and a fast client. mstsc may lag at HiDPI.": Translation(
            "以视网膜分辨率采集主屏，画面更清晰，像素量约为原来的 4 倍。建议配合 H.264 和高性能客户端使用。mstsc 可能出现延迟。",
            "以 Retina 解析度擷取主螢幕，畫面更清晰，像素量約為原來的 4 倍。建議搭配 H.264 和高效能用戶端使用。mstsc 可能有延遲。",
            "メイン画面を Retina 解像度で取り込みます。鮮明になりますが、ピクセル数は約 4 倍です。H.264 と高速なクライアントを推奨します。mstsc では遅延が生じることがあります。"),
        "AAC audio": Translation("AAC 音频", "AAC 音訊", "AAC オーディオ"),
        "Compresses forwarded audio as AAC-LC (~11× less bandwidth than PCM). Clients without AAC fall back to PCM. Adds ~40–50 ms latency, so it's off by default.": Translation(
            "用 AAC-LC 压缩转发的音频，带宽约为 PCM 的 1/11。不支持 AAC 的客户端仍使用 PCM。压缩会增加约 40 至 50 毫秒延迟，默认关闭。",
            "用 AAC-LC 壓縮轉送的音訊，頻寬約為 PCM 的 1/11。不支援 AAC 的用戶端仍使用 PCM。壓縮會增加約 40 至 50 毫秒延遲，預設關閉。",
            "転送する音声を AAC-LC で圧縮し、帯域使用量を PCM の約 1/11 に抑えます。AAC 非対応の場合は PCM を使用します。約 40〜50 ミリ秒の遅延が加わるため、初期設定はオフです。"),

        // Display
        "Virtual display": Translation("虚拟屏", "虛擬顯示器", "仮想ディスプレイ"),
        "Headless virtual display": Translation("启用虚拟屏（无需外接显示器）", "啟用虛擬顯示器（無須連接實體螢幕）", "ヘッドレス仮想ディスプレイを使う"),
        "Use a virtual display for the remote desktop. The resolution below sets its initial size. By default the display adapts to the client’s resolution.": Translation(
            "在虚拟屏上显示远程桌面。下方分辨率决定初始尺寸，默认会根据客户端分辨率自动调整。",
            "在虛擬顯示器上顯示遠端桌面。下方的解析度決定初始大小，預設會依用戶端的解析度自動調整。",
            "リモートデスクトップに仮想ディスプレイを使います。下の解像度は初期サイズです。デフォルトではクライアントの解像度に合わせて自動調整されます。"),
        "Resolution": Translation("分辨率", "解析度", "解像度"),
        "Move windows to the remote session while connected": Translation(
            "连接时将窗口移到远程桌面",
            "連線時將視窗移到遠端桌面",
            "接続時にウインドウをリモート画面に移動"),
        "Windows move to the virtual display when a client connects and back to the Mac when it disconnects. You can skip Ctrl+Alt+G.": Translation(
            "连接时自动将 Mac 上的窗口移到虚拟屏，无需按 Ctrl+Alt+G。断开后移回本机屏幕。",
            "連線時自動將 Mac 上的視窗移到虛擬顯示器，無須按 Ctrl+Alt+G。中斷後移回本機螢幕。",
            "接続時に Mac のウインドウを仮想ディスプレイへ自動で移動します。Ctrl+Alt+G を押す必要はありません。切断時に Mac の画面へ戻します。"),
        "Make the remote display the main one while connected": Translation(
            "连接期间将远程屏幕设为主屏",
            "連線期間將遠端螢幕設為主螢幕",
            "接続中はリモート画面をメインにする"),
        "The Dock, menu bar and new windows appear in the remote session. The Mac’s screen stays on as a second display. When the last client disconnects, the Mac’s screen becomes the main display again and windows return to it.": Translation(
            "程序坞、菜单栏和新窗口显示在远程桌面，本机屏幕保持点亮并作为副屏。最后一个客户端断开后，本机屏幕恢复为主屏，窗口也会移回。",
            "Dock、選單列和新視窗會顯示在遠端桌面，本機螢幕保持開啟並作為副螢幕。最後一個用戶端中斷連線後，本機螢幕恢復為主螢幕，視窗也會移回。",
            "Dock、メニューバー、新しいウインドウがリモート画面に表示され、Mac の画面はサブとして点灯します。最後のクライアントが切断すると、Mac の画面がメインに戻り、ウインドウも戻ります。"),
        "Use all of the client's monitors (experimental)": Translation(
            "使用客户端的所有显示器（实验性）",
            "使用用戶端的所有顯示器（實驗性）",
            "クライアントの全ディスプレイを使う（試験中）"),
        "Using multiple displays in mstsc or Windows App creates one virtual display per client screen at 1×. A single Retina display still uses 2× when HiDPI is enabled.": Translation(
            "在 mstsc 或 Windows App 中启用多显示器后，每台客户端显示器对应一块虚拟屏。多屏会话使用 1 倍缩放。虚拟屏启用 HiDPI 时，单屏视网膜客户端仍可使用 2 倍缩放。",
            "在 mstsc 或 Windows App 中啟用多部顯示器後，用戶端的每部顯示器各對應一部虛擬顯示器。多螢幕連線使用 1 倍縮放。虛擬顯示器啟用 HiDPI 時，單螢幕 Retina 用戶端仍可使用 2 倍縮放。",
            "mstsc や Windows App で複数画面を有効にすると、クライアントの各画面に仮想ディスプレイを 1 台ずつ割り当てます。複数画面では等倍、HiDPI 有効時に Retina 画面が 1 台なら 2 倍で表示します。"),
        "Needs the headless virtual display and “Keep local screen on” below.": Translation(
            "需要先启用虚拟屏，并在下方选择“保持本机屏幕开启”。",
            "請先啟用虛擬顯示器，並在下方選擇「保持本機螢幕開啟」。",
            "仮想ディスプレイを有効にして、下の「Mac の画面をオンのままにする」を選択してください。"),
        "Primary screen (while connected)": Translation("连接期间的主屏", "連線期間的主螢幕", "接続中のメイン画面"),
        "Physical panel": Translation("本机屏幕", "本機螢幕", "Mac の画面"),
        "Keep local screen on": Translation("保持本机屏幕开启", "保持本機螢幕開啟", "Mac の画面をオンのままにする"),
        "Detach — move apps to remote": Translation(
            "断开屏幕，将应用移到远程桌面",
            "中斷螢幕，將 App 移至遠端桌面",
            "切り離してアプリをリモートに移動"),
        "Blank — keep apps on Mac (lockable)": Translation(
            "黑屏，应用留在本机（可锁屏）",
            "黑畫面，App 留在本機（可鎖定）",
            "黒画面でアプリを Mac に残す（ロック可）"),
        "Blank — keep apps on Mac (can't lock)": Translation(
            "黑屏，应用留在本机（不可锁屏）",
            "黑畫面，App 留在本機（無法鎖定）",
            "黒画面でアプリを Mac に残す（ロック不可）"),
        "Detach/Blank auto-enable the virtual display. “Blank (can't lock)” uses capture — while engaged the Mac CANNOT be locked. “Blank (lockable)” shields with a black window and stays lockable.": Translation(
            "断开屏幕或黑屏时会自动启用虚拟屏。“不可锁屏”模式会独占屏幕，期间无法锁定 Mac。“可锁屏”模式用黑色窗口遮挡屏幕，仍可锁定 Mac。",
            "中斷螢幕或顯示黑畫面時會自動啟用虛擬顯示器。「無法鎖定」模式會獨佔螢幕，期間無法鎖定 Mac。「可鎖定」模式以黑色視窗遮住螢幕，仍可鎖定 Mac。",
            "切り離しと黒画面では仮想ディスプレイが自動的に有効になります。「ロック不可」は画面を占有するため、使用中は Mac をロックできません。「ロック可」は黒いウインドウで画面を覆うため、ロックできます。"),
        "Lock while away (experimental)": Translation("离开时锁屏（实验性）", "離開時鎖定螢幕（實驗性）", "離席時にロック（試験中）"),
        "Lock the Mac when the last client disconnects": Translation(
            "最后一个客户端断开时锁定 Mac",
            "最後一個用戶端中斷連線時鎖定 Mac",
            "最後のクライアントの切断時に Mac をロック"),
        "Unlock it automatically when a client reconnects": Translation(
            "客户端重新连接时自动解锁",
            "用戶端重新連線時自動解鎖",
            "再接続時に自動でロック解除"),
        "Needs one of the Detach/Blank modes above.": Translation(
            "需要先在上方选择断开屏幕或黑屏。",
            "請先在上方選擇中斷螢幕或黑畫面。",
            "上で切り離しまたは黒画面を選択してください。"),
        "Without automatic unlock you'll need to be at the Mac to unlock it — a remote-only Mac would be unreachable once it locks.": Translation(
            "未开启自动解锁时，锁屏后只能在 Mac 前手动解锁。如果只能远程访问这台 Mac，锁屏后将无法再连接。",
            "未開啟自動解鎖時，鎖定後只能在 Mac 前手動解鎖。若只能遠端存取這台 Mac，鎖定後將無法再連線。",
            "自動解除がオフの場合、ロック後は Mac の前で解除する必要があります。リモートでしか操作できない Mac はロック後に使えなくなります。"),
        "The screen saver starts about 25 seconds after you disconnect. In Lock Screen settings, set “Require password after screen saver begins” to Immediately to lock the Mac. Automatic unlock enters your password on the lock screen. Anyone at the Mac can then access your desktop.": Translation(
            "断开约 25 秒后会启动屏幕保护程序。请在“锁定屏幕”中将启动屏幕保护程序后要求输入密码的时间设为“立即”，否则不会立即锁定。自动解锁会在锁屏界面输入账户密码。解锁后，任何在这台 Mac 前的人都能访问你的桌面。",
            "中斷約 25 秒後會啟動螢幕保護程式。請在「鎖定畫面」中將啟動螢幕保護程式後要求輸入密碼的時間設為「立即」，否則不會立即鎖定。自動解鎖會在鎖定畫面輸入帳號密碼。解鎖後，任何在這台 Mac 前的人都能存取你的桌面。",
            "切断から約 25 秒後にスクリーンセーバを開始します。確実にロックするには「ロック画面」でスクリーンセーバ開始後にパスワードを要求する時間を「すぐに」に設定してください。自動解除ではロック画面にパスワードを入力します。解除中は Mac の前にいる誰でもデスクトップを操作できます。"),

        // Input
        "Keyboard": Translation("键盘", "鍵盤", "キーボード"),
        "Layout": Translation("布局", "佈局", "配列"),
        "The client layout is detected automatically. You can override it without changing the Mac’s input source.": Translation(
            "默认自动识别客户端键盘布局，也可手动指定。不会更改 Mac 的输入法。",
            "預設自動偵測用戶端鍵盤佈局，也可手動指定。不會更改 Mac 的輸入方式。",
            "通常はクライアントの配列を自動検出します。手動で指定しても Mac の入力ソースは変わりません。"),
        "Windows shortcuts": Translation("Windows 快捷键", "Windows 快速鍵", "Windows ショートカット"),
        "Remap Ctrl → Cmd (copy/paste etc.)": Translation(
            "将 Ctrl 映射为 Cmd（复制、粘贴等）",
            "將 Ctrl 對應至 Cmd（拷貝、貼上等）",
            "Ctrl を Cmd に割り当てる（コピー、ペーストなど）"),
        "Mouse": Translation("鼠标", "滑鼠", "マウス"),
        "Reverse scroll direction": Translation("反转滚动方向", "反轉捲動方向", "スクロール方向を反転"),
        "For a Mac with natural scrolling on, if remote scrolling comes out backwards.": Translation(
            "Mac 启用自然滚动后，若远程滚动方向相反，请开启此项。",
            "Mac 啟用自然捲動後，若遠端捲動方向相反，請開啟此項。",
            "Mac のナチュラルなスクロールがオンで、リモート操作で逆向きに動く場合に有効にします。"),
        "App switching": Translation("切换应用", "切換 App", "アプリの切り替え"),
        "Option+Tab switches apps": Translation(
            "用 Option+Tab 切换应用",
            "用 Option+Tab 切換 App",
            "Option+Tab でアプリを切り替える"),
        "Option+Q quits apps": Translation("用 Option+Q 退出应用", "用 Option+Q 結束 App", "Option+Q でアプリを終了"),
        "App-switcher HUD overlay": Translation("显示应用切换浮层", "顯示 App 切換浮層", "アプリ切り替え画面を表示"),
        "Un-minimize on Cmd+Tab": Translation(
            "用 Cmd+Tab 恢复最小化窗口",
            "用 Cmd+Tab 還原已縮到最小的視窗",
            "Cmd+Tab で最小化したウインドウを戻す"),
        "Keep Ctrl unmapped in these apps (e.g. editors with an embedded terminal, so Ctrl+C stays SIGINT). Standalone terminals are auto-excluded.": Translation(
            "在以下应用中保留 Ctrl 原有功能。例如，在带内置终端的编辑器中，Ctrl+C 仍发送 SIGINT。独立终端应用会自动排除。",
            "在下列 App 中保留 Ctrl 原有功能。例如，在內建終端機的編輯器中，Ctrl+C 仍會傳送 SIGINT。獨立的終端機 App 會自動排除。",
            "次のアプリでは Ctrl の割り当てを変えません。例えばエディタ内のターミナルで Ctrl+C を押すと従来どおり SIGINT を送信できます。単体のターミナルアプリは自動的に除外されます。"),
        "Add app…": Translation("添加应用…", "加入 App…", "アプリを追加…"),
        "Clear list": Translation("清空列表", "清除列表", "リストを消去"),

        // Redirection
        "The connecting client must also opt in to each redirection.": Translation(
            "每项重定向也需要在连接的客户端上开启。",
            "每項重新導向也需在連線的用戶端開啟。",
            "各リダイレクトは接続元のクライアント側でも有効にしてください。"),
        "Drive": Translation("驱动器", "磁碟機", "ドライブ"),
        "Drive redirection": Translation("驱动器重定向", "磁碟機重新導向", "ドライブのリダイレクト"),
        "The client's drive mounts on the Mac as a real volume (read-write).": Translation(
            "将客户端驱动器挂载为 Mac 上可读写的宗卷。",
            "將用戶端磁碟機掛載為 Mac 上可讀寫的卷宗。",
            "クライアントのドライブを Mac に読み書き可能なボリュームとしてマウントします。"),
        "Smart card": Translation("智能卡", "智慧卡", "スマートカード"),
        "Smart-card redirection": Translation("智能卡重定向", "智慧卡重新導向", "スマートカードのリダイレクト"),
        "Update smart-card handler…": Translation("更新智能卡驱动…", "更新智慧卡驅動程式…", "スマートカードドライバを更新…"),
        "Install smart-card handler…": Translation("安装智能卡驱动…", "安裝智慧卡驅動程式…", "スマートカードドライバをインストール…"),
        "The installed handler is too old. Update it to use smart cards.": Translation(
            "已安装的驱动版本过旧，更新后才能使用智能卡。",
            "已安裝的驅動程式版本過舊，更新後才能使用智慧卡。",
            "ドライバのバージョンが古いため、更新するまでスマートカードは使えません。"),
        "Handler installed": Translation("已安装驱动", "已安裝驅動程式", "ドライバはインストール済みです"),
        "The handler must be installed once (needs admin + a USB trigger device).": Translation(
            "首次安装驱动需要管理员权限和一个用于加载驱动的 USB 设备。",
            "首次安裝驅動程式需要管理員權限和一個用來載入驅動程式的 USB 裝置。",
            "初回はドライバのインストールに管理者権限とドライバの読み込みに使う USB デバイスが必要です。"),
        "Camera": Translation("摄像头", "相機", "カメラ"),
        "Camera redirection": Translation("摄像头重定向", "相機重新導向", "カメラのリダイレクト"),
        "Enable macrdp Camera…": Translation(
            "启用 macrdp Camera…",
            "啟用 macrdp Camera…",
            "macrdp Camera を有効にする…"),
        "Presents the client's webcam as a “macrdp Camera” in Photo Booth / Zoom / FaceTime. The system extension must be enabled once.": Translation(
            "在 Photo Booth、Zoom 和 FaceTime 中以“macrdp Camera”显示客户端摄像头。首次使用需启用系统扩展。",
            "在 Photo Booth、Zoom 和 FaceTime 中以「macrdp Camera」顯示用戶端相機。初次使用需啟用系統延伸功能。",
            "Photo Booth、Zoom、FaceTime でクライアントのカメラが「macrdp Camera」として表示されます。初回のみシステム機能拡張を有効にしてください。"),
        "Microphone": Translation("麦克风", "麥克風", "マイク"),
        "Microphone redirection": Translation("麦克风重定向", "麥克風重新導向", "マイクのリダイレクト"),
        "Update macrdp Microphone…": Translation(
            "更新 macrdp Microphone…",
            "更新 macrdp Microphone…",
            "macrdp Microphone を更新…"),
        "Install macrdp Microphone…": Translation(
            "安装 macrdp Microphone…",
            "安裝 macrdp Microphone…",
            "macrdp Microphone をインストール…"),
        "Remove…": Translation("移除…", "移除…", "削除…"),
        "Driver not installed": Translation("尚未安装驱动程序", "尚未安裝驅動程式", "ドライバ未インストール"),
        "Driver installed. A newer version is available.": Translation(
            "驱动程序已安装，此版 macrdp 附带更新版本。",
            "驅動程式已安裝，此版 macrdp 隨附更新版本。",
            "ドライバはインストール済みです。この macrdp に新しいバージョンが含まれています。"),
        "Driver installed": Translation("已安装驱动程序", "已安裝驅動程式", "ドライバはインストール済みです"),
        "Use the client’s microphone as “macrdp Microphone” in Zoom, FaceTime and QuickTime. Installing the driver requires an administrator. Core Audio restarts, briefly interrupting sound. Other accounts on this Mac can listen to the live stream.": Translation(
            "在 Zoom、FaceTime 和 QuickTime 中以“macrdp Microphone”显示客户端麦克风。首次安装驱动程序需要管理员权限。安装时会重启 Core Audio，声音会短暂中断。这台 Mac 上的其他账户也可收听实时音频。",
            "在 Zoom、FaceTime 和 QuickTime 中以「macrdp Microphone」顯示用戶端麥克風。首次安裝驅動程式需要管理員權限。安裝時會重新啟動 Core Audio，聲音會短暫中斷。這台 Mac 上的其他帳號也能收聽即時音訊。",
            "Zoom、FaceTime、QuickTime でクライアントのマイクが「macrdp Microphone」として表示されます。初回は管理者権限でドライバをインストールします。Core Audio が再起動し、一時的に音声が途切れます。この Mac のほかのアカウントも配信中の音声を聞くことができます。"),

        // Advanced
        "UDP multitransport": Translation("UDP 多传输", "UDP 多重傳輸", "UDP マルチトランスポート"),
        "Offer UDP multitransport": Translation("允许使用 UDP 多传输", "允許使用 UDP 多重傳輸", "UDP マルチトランスポートを許可"),
        "Move video onto UDP (experimental, clean link only)": Translation(
            "通过 UDP 发送视频（实验性，仅适用于稳定网络）",
            "透過 UDP 傳送影片（實驗性，僅適用於穩定網路）",
            "UDP でビデオを送信（試験中、安定回線のみ）"),
        "Moving video onto the reliable UDP tunnel helps on a clean, low-latency link. Under packet loss the picture can stall for a few seconds until it moves back to TCP. Auto-enables H.264. High-latency links never get UDP.": Translation(
            "在低延迟且稳定的链路上，使用可靠 UDP 隧道可改善视频传输。发生丢包时，画面可能停顿几秒后才切回 TCP。此项会自动启用 H.264。高延迟链路不会使用 UDP。",
            "在低延遲且穩定的網路上，使用可靠 UDP 通道可改善影片傳輸。發生封包遺失時，畫面可能停頓幾秒後才切回 TCP。此選項會自動啟用 H.264。高延遲網路不會使用 UDP。",
            "安定した低遅延の回線では、再送機能付き UDP トンネルによって映像転送を改善できます。パケット損失時は TCP に戻るまで数秒間、映像が止まることがあります。H.264 が自動的に有効になります。遅延の大きい回線では UDP を使いません。"),
        "Diagnostics": Translation("诊断", "診斷", "診断"),
        "Live statistics endpoint": Translation("实时统计接口", "即時統計介面", "リアルタイム統計用ソケット"),
        "Show live video bitrate, link RTT and frame rate in Status. Only your account can read the private socket. Nothing is written to disk. Click Apply to enable.": Translation(
            "在“状态”中查看实时视频码率、网络往返延迟和帧率。统计数据通过仅你的账户可读取的私有套接字提供，不写入磁盘。点击“应用”后生效。",
            "在「狀態」中查看即時影片位元率、網路往返延遲和影格率。統計資料透過只有你的帳號可讀取的私有通訊端提供，不會寫入磁碟。按「套用」後生效。",
            "「状態」でビデオのビットレート、往復時間、フレームレートを確認できます。自分のアカウントのみが読み取れる専用ソケットを使い、ディスクには書き込みません。「適用」で有効になります。"),
        "Local relay": Translation("本机中继", "本機轉送", "ローカル中継"),
        "Accept connections from a local relay": Translation(
            "接受本机中继转发的连接",
            "接受本機轉送的連線",
            "この Mac の中継サービスからの接続を許可"),
        "A tunnel or reverse proxy on this Mac can forward connections and report each client’s real address for sign-in limits and the audit log. Only your account can access the private socket. Click Apply to enable.": Translation(
            "供这台 Mac 上的隧道或反向代理使用。它们通过仅你的账户可访问的私有套接字转发连接，并向 macrdp 报告客户端真实地址，用于登录限制和审计日志。点击“应用”后生效。",
            "供這台 Mac 上的通道或反向代理伺服器使用。它們透過只有你的帳號可存取的私有通訊端轉送連線，並向 macrdp 回報用戶端實際位址，供登入限制和稽核記錄使用。按「套用」後生效。",
            "この Mac のトンネルやリバースプロキシ用です。自分のアカウント専用のソケットで接続を転送し、ログイン制限や監査ログに使うクライアントの実際のアドレスを macrdp に伝えます。「適用」で有効になります。"),
        "Extra flags": Translation("附加参数", "額外參數", "追加オプション"),
        "e.g. --bitrate 6": Translation("例如 --bitrate 6", "例如 --bitrate 6", "例 --bitrate 6"),
        "Passed verbatim to the server for anything not covered above.": Translation(
            "在此填写其他选项。内容将原样传给服务端。",
            "在此填寫其他選項。內容將原樣傳給伺服器。",
            "ここに入力した追加オプションはそのままサーバに渡されます。"),
        "Edit config.env directly…": Translation(
            "直接编辑 config.env…",
            "直接編輯 config.env…",
            "config.env を直接編集…"),
        "Open Logs": Translation("打开日志", "打開記錄", "ログを開く"),

        // Permissions
        "Permissions": Translation("权限", "權限", "アクセス権"),
        "Refresh status": Translation("刷新状态", "更新狀態", "状態を更新"),

        "Enable these permissions for macrdp.app. The controller reads their status from the server log.": Translation(
            "请为 macrdp.app 开启这些权限。控制器会从服务日志中读取权限状态。",
            "請為 macrdp.app 開啟這些權限。控制器會從伺服器記錄中讀取權限狀態。",
            "macrdp.app にこれらの権限を付与してください。コントローラはサーバのログから権限の状態を読み取ります。"),
        "Granted": Translation(
            "已授权",
            "已授權",
            "許可済み"),
        "Not granted": Translation(
            "未授权",
            "未授權",
            "未許可"),
        "Unknown — open to grant": Translation(
            "未知，请打开设置授权",
            "未知，請打開設定授權",
            "不明・設定で許可"),
        "Open System Settings…": Translation(
            "打开系统设置…",
            "打開系統設定…",
            "システム設定を開く…"),

        // Status
        "Server": Translation("服务", "伺服器", "サーバ"),
        "Running (PID %@)": Translation("运行中（PID %@）", "執行中（PID %@）", "実行中（PID %@）"),
        "Stopped": Translation("已停止", "已停止", "停止中"),
        "Uptime": Translation("运行时长", "執行時間", "稼働時間"),
        "Memory": Translation("内存", "記憶體", "メモリ"),
        "%@ MB (%@% of RAM)": Translation("%@ MB（占总内存的 %@%）", "%@ MB（佔總記憶體的 %@%）", "%@ MB（メモリ全体の %@%）"),
        "Client": Translation("客户端", "用戶端", "クライアント"),
        "connected": Translation("已连接", "已連線", "接続中"),
        "Address": Translation("地址", "位址", "アドレス"),
        "Windows build": Translation("Windows 内部版本", "Windows 組建", "Windows ビルド"),
        "No client connected.": Translation("暂无客户端连接。", "目前沒有用戶端連線。", "接続中のクライアントはありません。"),
        "Server not running.": Translation("服务未运行。", "伺服器未執行。", "サーバが停止しています。"),
        "Video (H.264)": Translation("视频（H.264）", "影片（H.264）", "ビデオ（H.264）"),
        "Frame rate": Translation("帧率", "影格率", "フレームレート"),
        "Link RTT": Translation("网络往返延迟", "網路往返延遲", "往復時間（RTT）"),
        "Standing queue": Translation("排队延迟", "排隊延遲", "キューの待ち時間"),
        "Frames sent": Translation("已发送帧数", "已傳送影格數", "送信フレーム数"),
        "Turn on “Live statistics endpoint” in Advanced (then Apply) to see bitrate, link RTT and frame-rate here. Shown only over H.264.": Translation(
            "在“高级”中开启“实时统计接口”并点击“应用”，即可查看码率、网络往返延迟和帧率。仅支持 H.264 会话。",
            "在「進階」中開啟「即時統計介面」並按「套用」，即可查看位元率、網路往返延遲及影格率。僅支援 H.264 連線。",
            "「詳細」で「リアルタイム統計用ソケット」をオンにして「適用」をクリックすると、ビットレート、往復時間、フレームレートが表示されます。H.264 接続時のみ利用できます。"),
        "%@ Mbps (ceiling %@)": Translation("%@ Mbps（上限 %@）", "%@ Mbps（上限 %@）", "%@ Mbps（上限 %@）"),

        // About
        "Version %@": Translation("版本 %@", "版本 %@", "バージョン %@"),
        "Server running (PID %@)": Translation("服务正在运行（PID %@）", "伺服器執行中（PID %@）", "サーバは実行中です（PID %@）"),
        "Server installed and stopped": Translation("服务已安装，当前已停止", "伺服器已安裝，目前已停止", "サーバはインストール済みで停止中です"),
        "Server not installed": Translation("尚未安装服务", "尚未安裝伺服器", "サーバはインストールされていません"),
        "Native RDP server for macOS.\n\nRDP clients connect over TLS to your Mac and get the desktop with keyboard, mouse, clipboard and audio, plus optional H.264 video, headless virtual displays, and drive, smart-card, camera and USB redirection.": Translation(
            "适用于 macOS 的原生 RDP 服务。\n\nRDP 客户端通过 TLS 连接到这台 Mac，可使用远程桌面、键盘、鼠标、剪贴板和音频。还可选用 H.264 视频、无头虚拟屏，以及驱动器、智能卡、摄像头和 USB 重定向。",
            "適用於 macOS 的原生 RDP 伺服器。\n\nRDP 用戶端透過 TLS 連接這台 Mac，可使用遠端桌面、鍵盤、滑鼠、剪貼板和音訊。另支援 H.264 影片、無實體螢幕的虛擬顯示器，以及磁碟機、智慧卡、相機和 USB 重新導向。",
            "macOS 用のネイティブ RDP サーバです。\n\nRDP クライアントから TLS 経由でこの Mac に接続し、デスクトップ、キーボード、マウス、クリップボード、オーディオを利用できます。H.264 ビデオ、ヘッドレス仮想ディスプレイ、ドライブ、スマートカード、カメラ、USB のリダイレクトにも対応します。"),
    ]
}
