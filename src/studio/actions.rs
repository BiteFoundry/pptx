use bitefoundry_tui_chrome::PaletteEntry;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RibbonTabId {
    File,
    #[default]
    Home,
    Insert,
    Draw,
    Design,
    Transitions,
    Animations,
    SlideShow,
    Review,
    View,
    // Contextual tabs follow the standard ones so `tab as usize` indexes both.
    ShapeFormat,
    PictureFormat,
    TableDesign,
    TableLayout,
    ChartDesign,
    ChartFormat,
    SlideMaster,
}

impl RibbonTabId {
    /// The standard tabs, always shown in this order.
    pub const ALL: [Self; 10] = Self::STANDARD;
    pub const STANDARD: [Self; 10] = [
        Self::File,
        Self::Home,
        Self::Insert,
        Self::Draw,
        Self::Design,
        Self::Transitions,
        Self::Animations,
        Self::SlideShow,
        Self::Review,
        Self::View,
    ];
    pub const CONTEXTUAL: [Self; 7] = [
        Self::ShapeFormat,
        Self::PictureFormat,
        Self::TableDesign,
        Self::TableLayout,
        Self::ChartDesign,
        Self::ChartFormat,
        Self::SlideMaster,
    ];
    pub const COUNT: usize = Self::STANDARD.len() + Self::CONTEXTUAL.len();

    pub fn is_contextual(self) -> bool {
        self as usize >= Self::STANDARD.len()
    }

    pub fn label(self, ko: bool) -> &'static str {
        let (en, kr) = match self {
            Self::File => ("File", "파일"),
            Self::Home => ("Home", "홈"),
            Self::Insert => ("Insert", "삽입"),
            Self::Draw => ("Draw", "그리기"),
            Self::Design => ("Design", "디자인"),
            Self::Transitions => ("Transitions", "전환"),
            Self::Animations => ("Animations", "애니메이션"),
            Self::SlideShow => ("Slide Show", "슬라이드 쇼"),
            Self::Review => ("Review", "검토"),
            Self::View => ("View", "보기"),
            Self::ShapeFormat => ("Shape Format", "도형 서식"),
            Self::PictureFormat => ("Picture Format", "그림 서식"),
            Self::TableDesign => ("Table Design", "표 디자인"),
            Self::TableLayout => ("Layout", "레이아웃"),
            Self::ChartDesign => ("Chart Design", "차트 디자인"),
            Self::ChartFormat => ("Format", "서식"),
            Self::SlideMaster => ("Slide Master", "슬라이드 마스터"),
        };
        if ko {
            kr
        } else {
            en
        }
    }

    /// Key tip shown after F9. Contextual tips take two letters.
    pub fn keytip(self) -> &'static str {
        match self {
            Self::File => "F",
            Self::Home => "H",
            Self::Insert => "N",
            Self::Draw => "JI",
            Self::Design => "G",
            Self::Transitions => "K",
            Self::Animations => "A",
            Self::SlideShow => "S",
            Self::Review => "R",
            Self::View => "W",
            Self::ShapeFormat => "JD",
            Self::PictureFormat => "JP",
            Self::TableDesign => "JT",
            Self::TableLayout => "JL",
            Self::ChartDesign => "JC",
            Self::ChartFormat => "JA",
            Self::SlideMaster => "M",
        }
    }

    /// Standard tabs followed by the tabs of the current selection.
    pub fn visible(context: FocusContext) -> impl Iterator<Item = Self> {
        Self::STANDARD
            .into_iter()
            .chain(context.tabs().iter().copied())
    }
}

/// What the selection is, which decides the contextual tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FocusContext {
    #[default]
    None,
    Shape,
    Picture,
    Table,
    Chart,
    /// The master view, whatever is selected in it.
    SlideMaster,
}

impl FocusContext {
    pub fn tabs(self) -> &'static [RibbonTabId] {
        use RibbonTabId::*;
        match self {
            Self::None => &[],
            Self::Shape => &[ShapeFormat],
            Self::Picture => &[PictureFormat],
            Self::Table => &[TableDesign, TableLayout],
            Self::Chart => &[ChartDesign, ChartFormat],
            Self::SlideMaster => &[SlideMaster],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionMeta {
    pub id: ActionId,
    pub tab: RibbonTabId,
    pub label_en: &'static str,
    pub label_ko: &'static str,
    pub shortcut: &'static str,
}

impl ActionMeta {
    pub fn label(&self, ko: bool) -> &'static str {
        if ko {
            self.label_ko
        } else {
            self.label_en
        }
    }
}

// The discriminants and the palette's original entry indices share one order.
macro_rules! actions {
    ($($tab:ident { $($id:ident, $en:literal, $ko:literal, $key:literal;)+ })+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ActionId { $($($id,)+)+ }

        pub const ACTIONS: &[ActionMeta] = &[
            $($(ActionMeta {
                id: ActionId::$id, tab: RibbonTabId::$tab,
                label_en: $en, label_ko: $ko, shortcut: $key,
            },)+)+
        ];
    };
}

actions! {
    File {
        NewDeck, "New deck", "새 프레젠테이션", "Ctrl+N";
        OpenDeck, "Open", "열기", "Ctrl+O";
        Save, "Save", "저장", "Ctrl+S";
        SaveAs, "Save as", "다른 이름으로 저장", "F12";
        Undo, "Undo", "실행 취소", "Ctrl+Z";
        Redo, "Redo", "다시 실행", "Ctrl+Y";
        ExportPdf, "Export PDF", "PDF 내보내기", "";
        ExportPng, "Export PNG", "PNG 내보내기", "";
        ExportMarkdown, "Export Markdown", "마크다운 내보내기", "";
        PrintDeck, "Print", "인쇄", "Ctrl+P";
        Quit, "Quit", "종료", "Ctrl+Q";
    }
    Home {
        NewSlide, "New slide", "새 슬라이드", "Ctrl+M / Alt+M";
        DuplicateSlide, "Duplicate", "복제", "Ctrl+D";
        DeleteSlide, "Delete", "삭제", "Delete";
        ToggleSlideHidden, "Hide / show", "숨기기 전환", "";
        MoveSlideUp, "Move up", "위로 이동", "Alt+Up";
        MoveSlideDown, "Move down", "아래로 이동", "Alt+Down";
        EditTitle, "Edit title", "제목 편집", "F2";
        EditBody, "Edit body", "본문 편집", "";
        EditNotes, "Edit notes", "노트 편집", "Shift+F2";
        Copy, "Copy", "복사", "Ctrl+C";
        Cut, "Cut", "잘라내기", "Ctrl+X";
        Paste, "Paste", "붙여넣기", "Ctrl+V";
        GroupShapes, "Group", "그룹화", "Ctrl+G";
        UngroupShapes, "Ungroup", "그룹 해제", "Ctrl+Shift+G";
        BringForward, "Bring forward", "앞으로", "";
        SendBackward, "Send backward", "뒤로", "";
        BringToFront, "Bring to front", "맨 앞으로", "";
        SendToBack, "Send to back", "맨 뒤로", "";
        AlignLeft, "Align left", "왼쪽 맞춤", "";
        AlignCenter, "Align center", "가운데 맞춤", "";
        AlignRight, "Align right", "오른쪽 맞춤", "";
        AlignTop, "Align top", "위쪽 맞춤", "";
        AlignMiddle, "Align middle", "중간 맞춤", "";
        AlignBottom, "Align bottom", "아래쪽 맞춤", "";
        DistributeH, "Distribute horizontally", "가로 간격 맞춤", "";
        DistributeV, "Distribute vertically", "세로 간격 맞춤", "";
    }
    Insert {
        InsertTextBox, "Text box", "텍스트 상자", "";
        InsertRect, "Rectangle", "직사각형", "";
        InsertRoundRect, "Rounded rectangle", "둥근 직사각형", "";
        InsertEllipse, "Ellipse", "타원", "";
        InsertTable, "Table", "표", "";
    }
    Design {
        CycleLayout, "Next layout", "다음 레이아웃", "";
        BgLight, "Light background", "밝은 배경", "";
        BgDark, "Dark background", "어두운 배경", "";
        BgAccent, "Accent background", "강조 배경", "";
        ToggleTheme, "Switch theme", "테마 전환", "";
    }
    SlideShow {
        PlayFromStart, "From start", "처음부터", "F5";
        PlayFromCurrent, "From current", "현재부터", "Shift+F5";
        TogglePresenterHud, "Presenter HUD", "발표자 정보", "P";
    }
    Review {
        ToggleReviewDrawer, "Comments", "댓글", "";
        ToggleAuditDrawer, "Audit", "검사", "";
        QuickAuditToast, "Quick audit", "빠른 검사", "";
        ToggleNotes, "Focus notes", "노트 포커스", "";
    }
    View {
        ToggleFilesDrawer, "Files", "파일 목록", "";
        ToggleFilmstrip, "Filmstrip", "축소판", "";
        ToggleNotesPane, "Notes pane", "노트 창", "";
        ToggleTextUi, "Text view", "텍스트 보기", "F6";
        ZoomIn, "Zoom in", "확대", "Ctrl+=";
        ZoomOut, "Zoom out", "축소", "Ctrl+-";
        ZoomFit, "Fit", "화면에 맞춤", "Ctrl+0";
        ToggleLang, "Language", "언어", "F8";
        OpenPalette, "Command palette", "명령 팔레트", "Ctrl+K";
        OpenHelp, "Help", "도움말", "F1";
    }
    Home {
        FontFamily, "Font", "글꼴", "";
        FontSize, "Font size", "글꼴 크기", "";
        FontSizeUp, "Increase font size", "글꼴 크게", "Ctrl+Shift+>";
        FontSizeDown, "Decrease font size", "글꼴 작게", "Ctrl+Shift+<";
        ToggleBold, "Bold", "굵게", "Ctrl+B";
        ToggleItalic, "Italic", "기울임꼴", "Ctrl+I";
        ToggleUnderline, "Underline", "밑줄", "Ctrl+U";
        TextColor, "Font color", "글꼴 색", "";
        ToggleBullets, "Bullets", "글머리 기호", "";
        CycleAlign, "Text alignment", "텍스트 맞춤", "";
        ShapeFill, "Shape fill", "도형 채우기", "";
        ShapeOutline, "Shape outline", "도형 윤곽선", "";
        LayoutGallery, "Layout", "레이아웃", "";
        ShapeGallery, "Shapes", "도형", "";
        ArrangeMenu, "Arrange", "정렬", "";
    }
    Design {
        ThemeGallery, "Themes", "테마", "";
    }
    Insert {
        InsertArrow, "Arrow", "화살표", "";
        InsertPicture, "Picture", "그림", "";
        InsertChart, "Chart", "차트", "";
        InsertConnector, "Connector", "연결선", "";
        InsertHyperlink, "Hyperlink", "하이퍼링크", "";
    }
    View {
        ToggleFormatDrawer, "Format", "서식", "Ctrl+1";
    }
    File {
        ReloadDeck, "Reload", "다시 불러오기", "F10";
        ExportHtml, "Export HTML", "HTML 내보내기", "";
        ExportSvg, "Export SVG", "SVG 내보내기", "";
        ImportMarkdown, "Import Markdown", "마크다운 가져오기", "";
        DocProperties, "Properties", "문서 속성", "";
        SanitizeDeck, "Sanitize", "개인정보 제거", "";
        FillTemplate, "Fill template", "템플릿 채우기", "";
    }
    Home {
        PasteSpecial, "Paste special", "선택하여 붙여넣기", "Ctrl+Shift+V";
        FormatPainter, "Format painter", "서식 복사", "Ctrl+Shift+C";
        ToggleStrikethrough, "Strikethrough", "취소선", "";
        ToggleSubscript, "Subscript", "아래 첨자", "";
        ToggleSuperscript, "Superscript", "위 첨자", "";
        ClearFormatting, "Clear formatting", "서식 지우기", "";
        ToggleNumbering, "Numbering", "번호 매기기", "";
        IndentIncrease, "Increase indent", "들여쓰기", "";
        IndentDecrease, "Decrease indent", "내어쓰기", "";
        FindText, "Find", "찾기", "Ctrl+F";
        ReplaceText, "Replace", "바꾸기", "Ctrl+H";
        SelectAll, "Select all", "모두 선택", "Ctrl+A";
    }
    Insert {
        InsertTableGrid, "Insert table", "표 삽입", "";
    }
    ChartDesign {
        EditChartData, "Edit data", "데이터 편집", "";
    }
    PictureFormat {
        ReplacePicture, "Change picture", "그림 바꾸기", "";
        CropPicture, "Crop", "자르기", "";
    }
    Insert {
        RemoveHyperlink, "Remove link", "링크 제거", "";
        OpenHyperlink, "Open link", "링크 열기", "";
    }
    Design {
        FormatBackground, "Format background", "배경 서식", "";
        SlideSize, "Slide size", "슬라이드 크기", "";
        HeaderFooter, "Header & footer", "머리글/바닥글", "";
    }
    ShapeFormat {
        FlipH, "Flip horizontal", "좌우 대칭", "";
        FlipV, "Flip vertical", "상하 대칭", "";
        Rotate90Cw, "Rotate right 90°", "오른쪽으로 90° 회전", "";
        Rotate90Ccw, "Rotate left 90°", "왼쪽으로 90° 회전", "";
        ToggleLock, "Lock / unlock", "잠금 전환", "";
    }
    View {
        ToggleSnap, "Snap to guides", "안내선에 맞춤", "";
    }
    ShapeFormat {
        EditSizePos, "Size & position", "크기 및 위치", "F4";
    }
    TableLayout {
        TableInsertRow, "Insert row", "행 삽입", "";
        TableDeleteRow, "Delete row", "행 삭제", "";
        TableInsertCol, "Insert column", "열 삽입", "";
        TableDeleteCol, "Delete column", "열 삭제", "";
        TableMergeCells, "Merge cells", "셀 병합", "";
        TableUnmergeCells, "Split cells", "셀 분할", "";
    }
    TableDesign {
        TableStyleGallery, "Table styles", "표 스타일", "";
    }
    View {
        ToggleRibbonCollapse, "Collapse ribbon", "리본 접기", "Ctrl+F1";
        ToggleKeyTips, "Key tips", "키 팁", "F9";
        ToggleIme, "Toggle Hangul IME", "한글 입력 전환", "Shift+Space";
    }
    View {
        ViewNormal, "Normal", "기본", "";
        ViewSlideSorter, "Slide sorter", "여러 슬라이드", "";
        ViewSlideMaster, "Slide master", "슬라이드 마스터", "";
        ViewFocus, "Focus", "집중 모드", "";
        ToggleRulers, "Rulers", "눈금자", "";
        ToggleGridlines, "Gridlines", "눈금선", "";
        ToggleGuides, "Guides", "안내선", "";
        ToggleSelectionPane, "Selection pane", "선택 창", "Alt+F10";
        OpenThemePicker, "App theme", "앱 테마", "";
        OpenPreferences, "Preferences", "환경설정", "";
        ToggleMouseCapture, "Mouse capture", "마우스 캡처", "";
    }
    SlideMaster {
        CloseMasterView, "Close master", "마스터 닫기", "";
        MasterEditBackground, "Background", "배경", "";
        MasterRenameLayout, "Rename", "이름 바꾸기", "";
        MasterInsertPlaceholder, "Placeholder", "개체 틀", "";
        MasterInsertShape, "Shape", "도형", "";
    }
    Home {
        AddSection, "Add section", "구역 추가", "";
        RenameSection, "Rename section", "구역 이름 바꾸기", "";
        DeleteSection, "Remove section", "구역 제거", "";
        ToggleSectionCollapse, "Collapse section", "구역 접기/펼치기", "";
    }
    Draw {
        DrawSelect, "Select", "선택", "";
        DrawPen, "Pen", "펜", "";
        DrawHighlighter, "Highlighter", "형광펜", "";
        DrawEraser, "Eraser", "지우개", "";
        DrawColor, "Ink color", "잉크 색", "";
    }
    Transitions {
        ToggleTransitionsDrawer, "Transitions", "전환", "";
        TransitionNone, "None", "없음", "";
        TransitionFade, "Fade", "밝기 변화", "";
        TransitionPush, "Push", "밀어내기", "";
        TransitionWipe, "Wipe", "닦아내기", "";
        TransitionMorph, "Morph", "모핑", "";
        TransitionApplyAll, "Apply to all", "모두 적용", "";
    }
    Animations {
        ToggleAnimationsDrawer, "Animations", "애니메이션", "";
        AddAnimation, "Add animation", "애니메이션 추가", "";
        AnimMoveUp, "Move earlier", "앞으로 이동", "";
        AnimMoveDown, "Move later", "뒤로 이동", "";
        AnimDelete, "Remove", "제거", "";
    }
    File {
        MergeDeck, "Merge deck", "덱 병합", "";
    }
    Review {
        DiffDeck, "Compare deck", "덱 비교", "";
    }
    File {
        SplitDeck, "Split deck", "덱 분할", "";
    }
    Design {
        EditThemeVariant, "Theme colors & fonts", "테마 색/글꼴", "";
    }
    Insert {
        InsertMedia, "Audio / Video", "오디오/비디오", "";
    }
    SlideShow {
        ManageCustomShows, "Custom shows", "사용자 지정 쇼", "";
        PlayCustomShow, "Play custom show", "사용자 지정 쇼 재생", "";
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RibbonGroup {
    pub label_en: &'static str,
    pub label_ko: &'static str,
    pub actions: &'static [ActionId],
}

macro_rules! group {
    ($en:literal, $ko:literal, $($id:ident),+) => {
        RibbonGroup {
            label_en: $en,
            label_ko: $ko,
            actions: &[$(ActionId::$id),+],
        }
    };
}

// Indexed by RibbonTabId. An action can appear on multiple tabs or only in the palette.
// New groups go after the existing ones so established buttons keep their place.
pub const RIBBON_GROUPS: [&[RibbonGroup]; RibbonTabId::COUNT] = [
    &[
        group!("File", "파일", NewDeck, OpenDeck, Save, SaveAs),
        group!(
            "Export",
            "내보내기",
            ExportPdf,
            ExportPng,
            ExportMarkdown,
            PrintDeck
        ),
        group!("Exit", "종료", Quit),
        group!("Document", "문서", ReloadDeck, DocProperties, SanitizeDeck),
        group!(
            "Convert",
            "변환",
            ExportHtml,
            ExportSvg,
            ImportMarkdown,
            FillTemplate
        ),
        group!("Decks", "덱", MergeDeck, SplitDeck),
        group!("Options", "옵션", OpenThemePicker, OpenPreferences),
    ],
    &[
        group!("Slides", "슬라이드", NewSlide, LayoutGallery),
        group!(
            "Font",
            "글꼴",
            FontFamily,
            FontSize,
            ToggleBold,
            ToggleItalic,
            ToggleUnderline,
            TextColor
        ),
        group!("Paragraph", "단락", ToggleBullets, CycleAlign),
        group!(
            "Drawing",
            "그리기",
            InsertTextBox,
            ShapeGallery,
            ShapeFill,
            ArrangeMenu
        ),
        group!(
            "Clipboard",
            "클립보드",
            Paste,
            PasteSpecial,
            Cut,
            Copy,
            FormatPainter
        ),
        group!(
            "Text effects",
            "텍스트 효과",
            ToggleStrikethrough,
            ToggleSubscript,
            ToggleSuperscript,
            ClearFormatting
        ),
        group!(
            "Lists",
            "목록",
            ToggleNumbering,
            IndentDecrease,
            IndentIncrease
        ),
        group!(
            "Editing",
            "편집",
            FindText,
            ReplaceText,
            SelectAll,
            EditBody
        ),
    ],
    &[
        group!("Drawing", "그리기", InsertTextBox, ShapeGallery),
        group!(
            "Objects",
            "개체",
            InsertPicture,
            InsertTable,
            InsertChart,
            InsertConnector
        ),
        group!(
            "Links and comments",
            "링크 및 댓글",
            InsertHyperlink,
            ToggleReviewDrawer
        ),
        group!(
            "More",
            "추가",
            InsertTableGrid,
            RemoveHyperlink,
            OpenHyperlink,
            HeaderFooter
        ),
        group!("Media", "미디어", InsertMedia),
    ],
    // Draw
    &[
        group!(
            "Tools",
            "도구",
            DrawSelect,
            DrawPen,
            DrawHighlighter,
            DrawEraser
        ),
        group!("Ink", "잉크", DrawColor),
    ],
    &[
        group!("Design", "디자인", ThemeGallery, LayoutGallery),
        group!("Background", "배경", BgLight, BgDark, BgAccent),
        group!(
            "Customize",
            "사용자 지정",
            SlideSize,
            FormatBackground,
            CycleLayout
        ),
        group!("Variants", "적용", EditThemeVariant),
    ],
    // Transitions
    &[
        group!(
            "Transition to this slide",
            "이 슬라이드로 전환",
            TransitionNone,
            TransitionFade,
            TransitionPush,
            TransitionWipe,
            TransitionMorph
        ),
        group!(
            "Timing",
            "타이밍",
            TransitionApplyAll,
            ToggleTransitionsDrawer
        ),
    ],
    // Animations
    &[
        group!(
            "Animation",
            "애니메이션",
            AddAnimation,
            AnimMoveUp,
            AnimMoveDown,
            AnimDelete
        ),
        group!("Advanced", "고급", ToggleAnimationsDrawer),
    ],
    &[
        group!(
            "Slide show",
            "슬라이드 쇼",
            PlayFromStart,
            PlayFromCurrent,
            TogglePresenterHud
        ),
        group!("Custom", "사용자 지정", ManageCustomShows, PlayCustomShow),
    ],
    &[
        group!(
            "Review",
            "검토",
            ToggleReviewDrawer,
            ToggleAuditDrawer,
            QuickAuditToast,
            EditNotes
        ),
        group!("Compare", "비교", DiffDeck),
    ],
    &[
        group!(
            "Panes",
            "창",
            ToggleFilesDrawer,
            ToggleFilmstrip,
            ToggleNotesPane,
            ToggleFormatDrawer,
            ToggleTextUi
        ),
        group!("Zoom", "확대/축소", ZoomOut, ZoomIn, ZoomFit),
        group!(
            "Studio",
            "스튜디오",
            ToggleTheme,
            ToggleLang,
            OpenPalette,
            OpenHelp
        ),
        group!(
            "Show",
            "표시",
            ToggleSnap,
            ToggleRibbonCollapse,
            ToggleKeyTips,
            ToggleIme
        ),
        group!(
            "Presentation views",
            "프레젠테이션 보기",
            ViewNormal,
            ViewSlideSorter,
            ViewSlideMaster,
            ViewFocus
        ),
        group!(
            "Sections",
            "구역",
            AddSection,
            RenameSection,
            DeleteSection,
            ToggleSectionCollapse
        ),
        group!(
            "Rulers and guides",
            "눈금자 및 안내선",
            ToggleRulers,
            ToggleGridlines,
            ToggleGuides
        ),
        group!("Window", "창 표시", ToggleSelectionPane, ToggleMouseCapture),
    ],
    // ShapeFormat
    &[
        group!("Shape styles", "도형 스타일", ShapeFill, ShapeOutline),
        group!(
            "Arrange",
            "정렬",
            BringForward,
            SendBackward,
            BringToFront,
            SendToBack,
            GroupShapes,
            UngroupShapes
        ),
        group!(
            "Align",
            "맞춤",
            AlignLeft,
            AlignCenter,
            AlignRight,
            AlignTop,
            AlignMiddle,
            AlignBottom,
            DistributeH,
            DistributeV
        ),
        group!("Rotate", "회전", Rotate90Cw, Rotate90Ccw, FlipH, FlipV),
        group!("Size", "크기", EditSizePos, ToggleLock),
    ],
    // PictureFormat
    &[
        group!("Adjust", "조정", ReplacePicture, CropPicture),
        group!("Picture styles", "그림 스타일", ShapeOutline),
        group!(
            "Arrange",
            "정렬",
            BringForward,
            SendBackward,
            Rotate90Cw,
            FlipH,
            FlipV
        ),
        group!("Size", "크기", EditSizePos, ToggleLock),
    ],
    // TableDesign
    &[
        group!("Table styles", "표 스타일", TableStyleGallery),
        group!("Shading", "음영", ShapeFill, ShapeOutline),
    ],
    // TableLayout
    &[
        group!(
            "Rows and columns",
            "행 및 열",
            TableInsertRow,
            TableDeleteRow,
            TableInsertCol,
            TableDeleteCol
        ),
        group!("Merge", "병합", TableMergeCells, TableUnmergeCells),
        group!("Size", "크기", EditSizePos),
    ],
    // ChartDesign
    &[
        group!("Data", "데이터", EditChartData),
        group!("Type", "종류", InsertChart),
    ],
    // ChartFormat
    &[
        group!("Shape styles", "도형 스타일", ShapeFill, ShapeOutline),
        group!(
            "Arrange",
            "정렬",
            BringForward,
            SendBackward,
            AlignLeft,
            AlignCenter
        ),
        group!("Size", "크기", EditSizePos),
    ],
    // SlideMaster
    &[
        group!(
            "Edit master",
            "마스터 편집",
            MasterInsertPlaceholder,
            MasterInsertShape,
            MasterRenameLayout,
            MasterEditBackground
        ),
        group!("Close", "닫기", CloseMasterView),
    ],
];

pub fn ribbon_groups(tab: RibbonTabId) -> &'static [RibbonGroup] {
    RIBBON_GROUPS[tab as usize]
}

pub fn tab_actions(tab: RibbonTabId) -> impl Iterator<Item = &'static ActionMeta> {
    ribbon_groups(tab)
        .iter()
        .flat_map(|group| group.actions)
        .copied()
        .map(meta)
}

pub fn meta(id: ActionId) -> &'static ActionMeta {
    &ACTIONS[id as usize]
}

impl ActionId {
    pub fn label(self, ko: bool) -> &'static str {
        meta(self).label(ko)
    }
}

pub fn palette_entries(ko: bool) -> Vec<PaletteEntry> {
    ACTIONS
        .iter()
        .map(|a| {
            PaletteEntry::new(a.label(ko), a.shortcut).with_detail(format!(
                "{} · {}",
                a.tab.label(ko),
                a.label(!ko)
            ))
        })
        .collect()
}

#[test]
fn ribbon_reuses_palette_entries_across_tabs() {
    use ActionId::*;
    use RibbonTabId::*;
    assert_eq!(meta(TogglePresenterHud).shortcut, "P");
    assert_eq!(meta(OpenPalette).shortcut, "Ctrl+K");
    assert_eq!(meta(ToggleIme).shortcut, "Shift+Space");
    assert_eq!(meta(ToggleLang).shortcut, "F8");
    for (tab, sizes) in [
        (File, &[4, 4, 1, 3, 4, 2, 2][..]),
        (Home, &[2, 6, 2, 4, 5, 4, 3, 4]),
        (Insert, &[2, 4, 2, 4, 1]),
        (Draw, &[4, 1]),
        (Design, &[2, 3, 3, 1]),
        (Transitions, &[5, 2]),
        (Animations, &[4, 1]),
        (SlideShow, &[3, 2]),
        (Review, &[4, 1]),
        (View, &[5, 3, 4, 4, 4, 4, 3, 2]),
        (ShapeFormat, &[2, 6, 8, 4, 2]),
        (PictureFormat, &[2, 1, 5, 2]),
        (TableDesign, &[1, 2]),
        (TableLayout, &[4, 2, 1]),
        (ChartDesign, &[1, 1]),
        (ChartFormat, &[2, 4, 1]),
        (SlideMaster, &[4, 1]),
    ] {
        assert!(ribbon_groups(tab)
            .iter()
            .map(|g| g.actions.len())
            .eq(sizes.iter().copied()));
        assert_eq!(tab_actions(tab).count(), sizes.iter().sum::<usize>());
        let mut ids: Vec<_> = tab_actions(tab).map(|a| a.id).collect();
        ids.sort_by_key(|id| *id as usize);
        ids.dedup();
        assert_eq!(
            ids.len(),
            tab_actions(tab).count(),
            "{tab:?} repeats an action"
        );
    }
    // The first fourteen Home buttons keep their established order.
    assert!(tab_actions(Home).map(|a| a.id).take(14).eq([
        NewSlide,
        LayoutGallery,
        FontFamily,
        FontSize,
        ToggleBold,
        ToggleItalic,
        ToggleUnderline,
        TextColor,
        ToggleBullets,
        CycleAlign,
        InsertTextBox,
        ShapeGallery,
        ShapeFill,
        ArrangeMenu,
    ]));
    assert!(tab_actions(Design).any(|a| a.id == LayoutGallery));
    assert!(tab_actions(Insert).any(|a| a.id == InsertTextBox));
    // Every action is reachable from a ribbon tab, so none is palette-only.
    let all: Vec<_> = RibbonTabId::STANDARD
        .into_iter()
        .chain(RibbonTabId::CONTEXTUAL)
        .flat_map(|t| tab_actions(t).map(|a| a.id))
        .collect();
    let hidden: Vec<_> = ACTIONS
        .iter()
        .map(|a| a.id)
        .filter(|id| !all.contains(id))
        .collect();
    assert_eq!(
        hidden,
        [
            Undo,
            Redo,
            DuplicateSlide,
            DeleteSlide,
            ToggleSlideHidden,
            MoveSlideUp,
            MoveSlideDown,
            EditTitle,
            InsertRect,
            InsertRoundRect,
            InsertEllipse,
            ToggleNotes,
            FontSizeUp,
            FontSizeDown,
            InsertArrow,
        ]
    );
}

#[test]
fn contextual_tabs_follow_focus() {
    use RibbonTabId::*;
    assert_eq!(RibbonTabId::ALL, RibbonTabId::STANDARD);
    assert!(RibbonTabId::STANDARD.iter().all(|t| !t.is_contextual()));
    assert!(RibbonTabId::CONTEXTUAL.iter().all(|t| t.is_contextual()));
    assert_eq!(FocusContext::None.tabs(), &[]);
    assert_eq!(FocusContext::Shape.tabs(), &[ShapeFormat]);
    assert_eq!(FocusContext::Picture.tabs(), &[PictureFormat]);
    assert_eq!(FocusContext::Table.tabs(), &[TableDesign, TableLayout]);
    assert_eq!(FocusContext::Chart.tabs(), &[ChartDesign, ChartFormat]);
    assert_eq!(FocusContext::SlideMaster.tabs(), &[SlideMaster]);
    assert_eq!(RibbonTabId::visible(FocusContext::Table).count(), 12);
    let tips: Vec<_> = RibbonTabId::STANDARD
        .into_iter()
        .chain(RibbonTabId::CONTEXTUAL)
        .map(RibbonTabId::keytip)
        .collect();
    assert_eq!(
        tips,
        [
            "F", "H", "N", "JI", "G", "K", "A", "S", "R", "W", "JD", "JP", "JT", "JL", "JC", "JA",
            "M"
        ]
    );
    // Within what one selection shows, no tip repeats or starts another.
    use FocusContext as C;
    for context in [
        C::None,
        C::Shape,
        C::Picture,
        C::Table,
        C::Chart,
        C::SlideMaster,
    ] {
        let tips: Vec<_> = RibbonTabId::visible(context).map(|t| t.keytip()).collect();
        for (i, a) in tips.iter().enumerate() {
            for b in &tips[i + 1..] {
                assert!(!a.starts_with(b) && !b.starts_with(a), "{a} {b}");
            }
        }
    }
}
