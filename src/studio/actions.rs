use bitefoundry_tui_chrome::PaletteEntry;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RibbonTabId {
    File,
    #[default]
    Home,
    Insert,
    Design,
    SlideShow,
    Review,
    View,
}

impl RibbonTabId {
    pub const ALL: [Self; 7] = [
        Self::File,
        Self::Home,
        Self::Insert,
        Self::Design,
        Self::SlideShow,
        Self::Review,
        Self::View,
    ];

    pub fn label(self, ko: bool) -> &'static str {
        let (en, kr) = match self {
            Self::File => ("File", "파일"),
            Self::Home => ("Home", "홈"),
            Self::Insert => ("Insert", "삽입"),
            Self::Design => ("Design", "디자인"),
            Self::SlideShow => ("Slide Show", "슬라이드 쇼"),
            Self::Review => ("Review", "검토"),
            Self::View => ("View", "보기"),
        };
        if ko {
            kr
        } else {
            en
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
        NewSlide, "New slide", "새 슬라이드", "Ctrl+M";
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
pub const RIBBON_GROUPS: [&[RibbonGroup]; RibbonTabId::ALL.len()] = [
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
    ],
    &[
        group!("Design", "디자인", ThemeGallery, LayoutGallery),
        group!("Background", "배경", BgLight, BgDark, BgAccent),
    ],
    &[group!(
        "Slide show",
        "슬라이드 쇼",
        PlayFromStart,
        PlayFromCurrent,
        TogglePresenterHud
    )],
    &[group!(
        "Review",
        "검토",
        ToggleReviewDrawer,
        ToggleAuditDrawer,
        QuickAuditToast,
        EditNotes
    )],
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
    for (tab, sizes) in [
        (File, &[4, 4, 1][..]),
        (Home, &[2, 6, 2, 4]),
        (Insert, &[2, 4, 2]),
        (Design, &[2, 3]),
        (SlideShow, &[3]),
        (Review, &[4]),
        (View, &[5, 3, 4]),
    ] {
        assert!(ribbon_groups(tab)
            .iter()
            .map(|g| g.actions.len())
            .eq(sizes.iter().copied()));
        assert_eq!(tab_actions(tab).count(), sizes.iter().sum::<usize>());
    }
    assert!(tab_actions(Home).map(|a| a.id).eq([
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
}
