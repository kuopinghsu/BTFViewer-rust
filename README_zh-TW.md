# BTFViewer V2（Rust + Slint）

[English](README.md)

**狀態：預覽版。** BTFViewer V2 以 Rust 重新撰寫 BTFViewer 桌面應用程式與命令列工具，並採用原生的 [Slint](https://slint.dev) 使用者介面。整個程式是單一執行檔，不需要 Python、Qt 或 WebView。V2 仍在開發中，尚未取代 V1（`BTFViewer/builds/btf_viewer.py`）。已完成與尚未完成的項目記錄於 [PROGRESS.md](PROGRESS.md)，移植計畫請見 [BTFVIEWER_V2_RUST_SLINT_TODO.md](BTFVIEWER_V2_RUST_SLINT_TODO.md)。

V2 讀取與 V1 相同的輸入，分析結果以 [tests/](tests/README.md) 中的黃金測試資料與 V1 輸出逐項比對。各項統計的意義請參考 V1 的 [STATISTICS_zh-TW.md](../STATISTICS_zh-TW.md)；V2 採用相同的定義。

## 建置與執行

需求：穩定版 Rust 工具鏈（1.75 以上）。在 Linux 上，另需安裝 fontconfig、xkbcommon，以及 XCB shape 與 xfixes 擴充的開發套件（Debian/Ubuntu：`libfontconfig-dev libxkbcommon-dev libxcb-shape0-dev libxcb-xfixes0-dev`）。

```bash
cd BTFViewer/rust
make                                   # 以 release 模式建置整個 workspace
cargo run --release -p btfviewer       # 開啟圖形介面
cargo run --release -p btfviewer -- trace.btf          # 開啟追蹤資料
cargo run --release -p btfviewer -- info trace.btf     # 無視窗命令
```

release 執行檔位於 `target/release/btfviewer`（Windows 為 `btfviewer.exe`）。設定儲存在各使用者設定目錄中的 `settings.json`：

- macOS：`~/Library/Application Support/BTFViewer`
- Windows：`%APPDATA%\BTFViewer`
- Linux：`$XDG_CONFIG_HOME/BTFViewer` 或 `~/.config/BTFViewer`

設定 `BTFVIEWER_CONFIG_DIR` 可改用其他目錄。

支援的追蹤資料：`.btf`、`.btf.gz`、`.btf.bz2`，以及 ZIP 壓縮檔中的 `.btf`（`archive.zip::member.btf`）。V2 也能開啟可攜式工作區（`.btfw`），以及 V1 的工作階段與調查檔。

## 桌面應用程式

視窗沿用 V1 桌面版的版面配置。由上而下依序是選單列、圖示工具列，以及每份已開啟追蹤資料各一個分頁。其下由左至右依序是活動列（Analysis Findings、Investigation Notebook、Core Migration Heatmap、Trace Compare、Settings、Help）、時間軸，以及附有圖示列的右側面板（Statistics、Marks、Find，啟用 AI 助理時另有 AI）。最下方是狀態列。

- **時間軸：** Task View 或 Core View、水平或垂直版面、STI 與區間列、標籤波形、游標、書籤與註解、復原與重做，並可縮放到個別事件。展開的標籤列上的「More…」按鈕會開啟 Tag Settings：可重新命名通道、選擇資料格式（UInt32、Int32、Float32）與刻度（linear 或 log₂）、讓座標軸包含零、將設定套用到所有標籤通道，或重設設定。標籤設定會依追蹤檔分別記住。
- **統計資料：** 以卡片呈現 V1 的各個區段，類別與順序與 V1 相同（Overview、Triage、Timing、Scheduling、Sync、Detail），並包含 Distribution Explorer。唯一缺少的是 Deadlines / CPU budget，因為它需要先設定期限。可依類別或名稱篩選卡片、釘選與調整順序，也可排序表格。按一下列可反白對應的工作，按兩下可繪製其樣本（隨時間分布的散佈圖、直方圖與 CDF，並以分頁切換相關指標）；按一下 p50、p95 或 p99 數值可跳到該樣本。勾選「Limit to C1–Cn」可將統計資料與分析結果限定在游標範圍內，橫幅會隨時顯示目前的分析範圍，狀態列則會顯示分析情境（分析範圍、其時間長度，以及已放置的游標是否未被使用）。
- **分析結果與調查：** 附證據的規則式分析結果。可將分析結果、統計資料列、游標範圍及 Trace Compare 的變化加入調查，再儲存調查或匯出為報告。
- **Trace Compare：** 選擇 Navigate → Trace Compare… 可比較任意兩個已開啟的分頁（基準 A、候選 B）。對話方塊會顯示結論，並在側邊清單中列出 V1 的各個頁面：Overview（變化、摘要、所有工作）、CPU & Cores（主要工作、核心使用率、核心遷移、核心路徑）、Timing（執行、阻塞、到達間隔、回應）及 Contention（搶占、同步、互斥鎖）。工作頁面依變化幅度由大到小排序，並以成對長條顯示基準與候選值。Core Paths 頁面依「來源 → 目的」核心比較遷移次數。可將比較結果匯出為 HTML，或將某項變化加入調查。啟用 AI 助理後，「Ask AI about this」會解釋結論與目前顯示的頁面。
- **核心遷移熱圖：** 選擇 Navigate → Core Migration Heatmap…（或使用命令面板）。每一列是一條核心路徑（例如 c1→c3），每一欄是分析範圍內 32 個時間區間之一，顏色表示該處的遷移次數。可顯示前 5、10、25 條路徑或全部路徑，也可切換為來源 × 目的矩陣（超過 16 個核心時的預設檢視）；若追蹤資料中有鎖跳轉，還可只顯示鎖跳轉。按一下儲存格可列出移動的工作。「Focus this window」（或按兩下儲存格）會將 C1–C2 放在該時間區間、將時間軸縮放到該處，並在只有一個工作移動時反白該工作。「Migrations of …」會開啟來源核心的遷移清單。
- **遷移：** 在工作列（或 Core View 中的核心）上按右鍵，選擇「Migrations of …」。浮動面板會列出該工作或核心在分析範圍內的遷移，並附摘要：涉及的核心、最繁忙的路徑、間隔中位數及鎖跳轉次數。按一下某筆遷移可將時間軸縮放到該處；面板會保持開啟，方便逐筆查看。也可將摘要加入調查。
- **耗時作業在背景執行：** 載入（附進度列與 Cancel 按鈕）、統計資料、Trace Compare、報告匯出及工作區儲存，期間視窗仍可操作。
- **AI 助理（選用，預設關閉）：** 在 Settings → AI 中啟用並選擇供應者（Ollama、OpenAI、Google Gemini，或自訂的 OpenAI 相容端點）。啟用後，分析結果、統計資料列、遷移面板、核心遷移熱圖、Trace Compare 與調查筆記本上會出現「Ask AI」，右側面板也會如 V1 一樣多出「AI」頁面。所有「Ask AI」的回答都會進入該頁面的對話。頁首顯示供應者，以及資料留在本機或送往雲端（點選任一項可開啟 Settings → AI）。對話為空時，會依意圖（Start、Investigate、SMP、Verify、Compare）列出 V1 的範本。不適用的範本會以灰色顯示並說明原因，例如未放置兩個游標時的「Explain region」，或只開啟一個分頁時的 Trace Compare。最近使用的範本位於輸入框上方，「More…」列出其餘範本。輸入問題後按 Enter 送出（Shift+Enter 換行）。Stop 會放棄等待中的回答。回答中引用的時間會成為「Jump」與「Range」連結：Jump 會將時間軸置中並加上註記，Range 會放置 C1–C2 並縮放至該範圍。追蹤資料範圍外的時間不會成為連結。建議的後續問題會以按鈕顯示。狀態列顯示模型、回應時間與使用的 token 數。「⋯」選單可複製、儲存（Markdown）或清除對話。每個問題都會附上分析摘要（分析範圍、時間範圍、游標、核心與工作負載、最繁忙的核心路徑、分析結果及其證據時間）以及最近六輪對話。只會傳送分析結果，絕不傳送追蹤檔本身。API 金鑰從您指定的環境變數讀取，絕不儲存。每個回答都會標示為「AI · unverified」。您可以將回答以假設的形式保留在調查中，它會以淡色斜體顯示；證據則維持實心色條與粗體標題。V1 的工具呼叫（套用／略過／復原）、Auto-investigate、What-if 與 Optimize 尚未移植。
- **設定**（Ctrl+,）：佈景主題、介面文字大小、時間軸標籤字型、列高、標籤欄寬度、標籤波形樣式（step 或 linear）、要顯示的面板，以及 AI 助理。

### 鍵盤快速鍵

| 按鍵 | 動作 |
|---|---|
| Ctrl+K | 命令面板（列出所有命令及其快速鍵） |
| Ctrl+F、F3、Shift+F3 | 尋找、下一個符合項目、上一個符合項目 |
| Ctrl+, | 設定 |
| F6 | 在時間軸與右側面板之間移動鍵盤焦點 |
| ← →（垂直版面為 ↑ ↓） | 沿時間平移；按住 Shift 時跳到上一個或下一個邊界 |
| ↑ ↓（垂直版面為 ← →） | 捲動列 |
| + / −、F 或 Ctrl+0、Ctrl+R | 放大或縮小、顯示整份追蹤資料、縮放至游標範圍 |
| Tab、Shift+Tab | 反白下一個或上一個工作 |
| C、Shift+C | 切換游標、清除所有游標 |
| B、A、Ctrl+Shift+B | 切換書籤或註解 |
| Ctrl+Z、Ctrl+Y | 復原、重做 |
| H、V、D、I | 水平或垂直版面、切換佈景主題、切換 STI 列 |
| Ctrl+W、Ctrl+Tab | 關閉分頁、切換到下一個分頁 |
| Esc | 清除反白 |

右側面板取得鍵盤焦點時：

- **Statistics：** ↑ ↓ Home End 可在卡片標題與已展開卡片的列之間移動，→ ← 可展開或收合卡片，Enter 或 Space 可切換卡片或繪製該列。
- **Marks：** ↑ ↓ 選取標記，Delete 刪除標記。
- Esc 可將焦點移回時間軸。

## 命令列

`btfviewer <command>` 不開啟視窗即可執行。`btfviewer --help` 會列出所有命令及其選項。

| 命令 | 用途 |
|---|---|
| `info`、`health` | 追蹤資料摘要與結構健全度（`--json`） |
| `stats`、`report` | 統計區段（JSON）與報告（HTML、CSV、JSON） |
| `findings`、`migrations` | 規則式分析結果；核心遷移表（CSV） |
| `compare` | 基準與候選比較（文字、HTML、JSON）；Δ = Baseline A − Candidate B |
| `analyze`、`verify` | 以基準進行 CI 迴歸檢查；附結束代碼的規則檢查 |
| `slice`、`perfetto`、`snapshot` | 將時間範圍匯出為 `.btf`、Perfetto JSON，或將時間軸輸出為 PNG |
| `workspace`、`investigation` | 檢視或解開 `.btfw`；讀取、修復或匯出調查 |
| `ai-test` | 離線或連線的 AI 證據基準測試 |
| `version` | 版本與資料格式結構描述識別碼 |

接受 `--lo T --hi T` 的命令會將分析限定在該時間區間，與圖形介面中的「Limit to C1–Cn」相同。

## 架構

| Crate | 職責 |
|---|---|
| `crates/btf-core` | 輸入格式（gzip、bzip2、ZIP）、剖析器、追蹤資料模型、索引，以及繪圖用的細節層級資料 |
| `crates/btf-analysis` | 統計區段、分析結果與證據、健全度、Trace Compare、遷移與同步分析，以及調查模型 |
| `crates/btf-report` | HTML、CSV 與 JSON 報告；Perfetto；PNG；`.btfw` 工作區；以及 `verify` 與 `analyze` 檢查 |
| `crates/btf-ai` | 選用的 AI 供應者、工具與基準測試套件 |
| `desktop` | `btfviewer` 執行檔：命令列、Slint 介面（`desktop/ui/*.slint`）、應用程式狀態與檢視模型 |

相依方向為 Slint 介面 → desktop 檢視模型 → 核心與分析。`btf-core` 與 `btf-analysis` 從不相依於 Slint 或 `desktop`，因此圖形介面、命令列與報告共用每項指標的同一份實作。共用的追蹤資料不可變（`Arc<Trace>`）。在 UI 執行緒以外執行的工作會取得所需資料的快照，再將結果交回 UI 執行緒。若結果送達前使用者已變更分析範圍或分頁，該結果會被捨棄。

## 開發

```bash
cargo test --workspace                          # 單元測試與 V1 黃金比對
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
make smoke                                      # release 建置＋無介面冒煙測試
```

- [tests/README.md](tests/README.md) 與 [tests/parity/README.md](tests/parity/README.md) 說明黃金測試資料，以及如何由 V1 重新產生。
- [desktop/ui/README.md](desktop/ui/README.md) 說明介面檔案與無視窗快照掛鉤（`BTFVIEWER_SNAPSHOT=out.png`，以及在擷取前開啟面板、按鍵或按一下元件的選項）。
- [docs/v1-reference/](docs/v1-reference/README.md) 記錄 V2 必須保留的 V1 行為。
- CI（`.github/workflows/btf-viewer-ci.yml` 的 `rust` 工作）在 Ubuntu、macOS 與 Windows 上建置與測試，並上傳各平台的執行檔。
