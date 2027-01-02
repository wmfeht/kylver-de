// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UriCase {
    ValidEmptyAuth,
    ValidLocalhost,
    ValidPercentSpace,
    ValidUppercaseScheme,
    Empty,
    NonFileHttp,
    RawPath,
    BadAuthority,
    BadAuthorityIp,
    MissingPath,
    Query,
    Fragment,
    TruncatedPercent,
    BadHexPercent,
    RawNul,
    RawNewline,
    EncodedNul,
    EncodedNewline,
    EncodedDel,
    EncodedC1Control,
    ParentTraversal,
    EncodedTraversal,
    RelativePath,
    OversizedPath,
    OversizedUri,
    InvalidUtf8Percent,
}

impl UriCase {
    pub const ALL: &[Self] = &[
        Self::ValidEmptyAuth,
        Self::ValidLocalhost,
        Self::ValidPercentSpace,
        Self::ValidUppercaseScheme,
        Self::Empty,
        Self::NonFileHttp,
        Self::RawPath,
        Self::BadAuthority,
        Self::BadAuthorityIp,
        Self::MissingPath,
        Self::Query,
        Self::Fragment,
        Self::TruncatedPercent,
        Self::BadHexPercent,
        Self::RawNul,
        Self::RawNewline,
        Self::EncodedNul,
        Self::EncodedNewline,
        Self::EncodedDel,
        Self::EncodedC1Control,
        Self::ParentTraversal,
        Self::EncodedTraversal,
        Self::RelativePath,
        Self::OversizedPath,
        Self::OversizedUri,
        Self::InvalidUtf8Percent,
    ];

    pub const fn is_valid(self) -> bool {
        matches!(
            self,
            Self::ValidEmptyAuth
                | Self::ValidLocalhost
                | Self::ValidPercentSpace
                | Self::ValidUppercaseScheme
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileCase {
    ValidPngSmall,
    ValidPngLarge,
    ValidPng1x1,
    ValidJpeg,
    ValidWebp,
    ValidBmp,
    ValidGif,
    ValidBidiFilename,
    Missing,
    Symlink,
    Directory,
    Fifo,
    EmptyFile,
    OversizedSparse,
    UnsupportedSvg,
    UnsupportedTxt,
    UnsupportedAvif,
    UnsupportedExr,
    CorruptMagic,
    CorruptPngIdat,
    MismatchedJpegInPng,
    DimZero,
    DimOverWidth,
    DimOverAlloc,
    DimBomb,
    SymlinkParentDir,
}

impl FileCase {
    pub const ALL: &[Self] = &[
        Self::ValidPngSmall,
        Self::ValidPngLarge,
        Self::ValidPng1x1,
        Self::ValidJpeg,
        Self::ValidWebp,
        Self::ValidBmp,
        Self::ValidGif,
        Self::ValidBidiFilename,
        Self::Missing,
        Self::Symlink,
        Self::Directory,
        Self::Fifo,
        Self::EmptyFile,
        Self::OversizedSparse,
        Self::UnsupportedSvg,
        Self::UnsupportedTxt,
        Self::UnsupportedAvif,
        Self::UnsupportedExr,
        Self::CorruptMagic,
        Self::CorruptPngIdat,
        Self::MismatchedJpegInPng,
        Self::DimZero,
        Self::DimOverWidth,
        Self::DimOverAlloc,
        Self::DimBomb,
        Self::SymlinkParentDir,
    ];

    pub const fn portal_valid(self) -> bool {
        matches!(
            self,
            Self::ValidPngSmall
                | Self::ValidPngLarge
                | Self::ValidPng1x1
                | Self::ValidJpeg
                | Self::ValidWebp
                | Self::ValidBmp
                | Self::ValidGif
                | Self::ValidBidiFilename
                | Self::MismatchedJpegInPng
                | Self::SymlinkParentDir
        )
    }

    pub const fn compositor_expected_error(self) -> Option<u32> {
        match self {
            Self::ValidPngSmall
            | Self::ValidPngLarge
            | Self::ValidPng1x1
            | Self::ValidJpeg
            | Self::ValidWebp
            | Self::ValidBmp
            | Self::ValidGif
            | Self::ValidBidiFilename
            | Self::MismatchedJpegInPng
            | Self::SymlinkParentDir
            | Self::CorruptPngIdat => None,
            Self::Missing | Self::Symlink | Self::Directory | Self::Fifo => Some(1),
            Self::OversizedSparse => Some(3),
            Self::EmptyFile
            | Self::UnsupportedSvg
            | Self::UnsupportedTxt
            | Self::UnsupportedAvif
            | Self::UnsupportedExr
            | Self::CorruptMagic
            | Self::DimZero
            | Self::DimOverWidth
            | Self::DimOverAlloc
            | Self::DimBomb => Some(2),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetCase {
    Default,
    Background,
    Lockscreen,
    Both,
    InvalidString,
    InvalidType,
    InvalidPreviewType,
}

impl TargetCase {
    pub const fn is_valid(self) -> bool {
        matches!(
            self,
            Self::Default | Self::Background | Self::Lockscreen | Self::Both
        )
    }

    pub const fn option_str(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Background => Some("background"),
            Self::Lockscreen => Some("lockscreen"),
            Self::Both => Some("both"),
            Self::InvalidString => Some("panel"),
            Self::InvalidType | Self::InvalidPreviewType => None,
        }
    }

    pub const fn expected_wire_target(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Lockscreen => "lockscreen",
            Self::Default | Self::Both => "both",
            Self::InvalidString | Self::InvalidType | Self::InvalidPreviewType => "",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewCase {
    NoPreview,
    Approve,
    Cancel,
    Unavailable,
    DbusError,
    CloseDuringPreview,
    SymlinkPreviewRoot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WallpaperAction {
    SetWallpaper {
        slot: u8,
        target: TargetCase,
        preview: PreviewCase,
        file: FileCase,
    },
    UriCheck {
        case: UriCase,
    },
    InvalidOption {
        target: TargetCase,
    },
    InvalidHandle {
        oversized: bool,
    },
    DuplicateHandle,
    SetInhibit {
        slot: u8,
    },
    CloseInhibit {
        slot: u8,
    },
    DirectBridgeCall {
        file: FileCase,
        destroy_immediately: bool,
        unknown_target: bool,
    },
    StopCompositor,
    StartCompositor,
    RestartCompositor,
    ProbeSandboxGating,
    ProbeBridgeV1,
    ProbeControlledBridge,
    ProbePersistedTargets,
    ProbeDbusWire,
    ProbeConcurrencyAndPinning,
}

pub fn build_choices() -> Vec<Choice<WallpaperAction>> {
    let mut choices = Vec::new();
    let targets = [
        TargetCase::Default,
        TargetCase::Background,
        TargetCase::Lockscreen,
        TargetCase::Both,
    ];
    let previews = [
        PreviewCase::NoPreview,
        PreviewCase::Approve,
        PreviewCase::Cancel,
        PreviewCase::Unavailable,
        PreviewCase::DbusError,
        PreviewCase::CloseDuringPreview,
        PreviewCase::SymlinkPreviewRoot,
    ];
    for (idx, file) in FileCase::ALL.iter().copied().enumerate() {
        let target = targets[idx % targets.len()];
        let preview = if file.portal_valid() {
            previews[idx % previews.len()]
        } else {
            PreviewCase::NoPreview
        };
        let weight = if file.portal_valid() { 3 } else { 2 };
        choices.push(
            Choice::exact(WallpaperAction::SetWallpaper {
                slot: u8::try_from(idx % 4).unwrap_or(0),
                target,
                preview,
                file,
            })
            .weight(weight),
        );
    }
    for (idx, target) in targets.iter().copied().enumerate() {
        for preview in [
            PreviewCase::NoPreview,
            PreviewCase::Approve,
            PreviewCase::Cancel,
            PreviewCase::CloseDuringPreview,
        ] {
            let file = if idx % 2 == 0 {
                FileCase::ValidPngSmall
            } else {
                FileCase::ValidPngLarge
            };
            choices.push(
                Choice::exact(WallpaperAction::SetWallpaper {
                    slot: u8::try_from(idx).unwrap_or(0),
                    target,
                    preview,
                    file,
                })
                .weight(3),
            );
        }
    }
    for case in UriCase::ALL.iter().copied() {
        choices.push(Choice::exact(WallpaperAction::UriCheck { case }).weight(2));
    }
    for target in [
        TargetCase::InvalidString,
        TargetCase::InvalidType,
        TargetCase::InvalidPreviewType,
    ] {
        choices.push(Choice::exact(WallpaperAction::InvalidOption { target }).weight(2));
    }
    choices.push(Choice::exact(WallpaperAction::InvalidHandle {
        oversized: true,
    }));
    choices.push(Choice::exact(WallpaperAction::InvalidHandle {
        oversized: false,
    }));
    choices.push(Choice::exact(WallpaperAction::DuplicateHandle).weight(2));
    for slot in 0..2_u8 {
        choices.push(Choice::exact(WallpaperAction::SetInhibit { slot }).weight(2));
        choices.push(Choice::exact(WallpaperAction::CloseInhibit { slot }).weight(2));
    }
    choices.push(
        Choice::exact(WallpaperAction::DirectBridgeCall {
            file: FileCase::ValidPngSmall,
            destroy_immediately: true,
            unknown_target: false,
        })
        .weight(2),
    );
    choices.push(
        Choice::exact(WallpaperAction::DirectBridgeCall {
            file: FileCase::ValidPngSmall,
            destroy_immediately: false,
            unknown_target: true,
        })
        .weight(2),
    );
    for file in [
        FileCase::Symlink,
        FileCase::Fifo,
        FileCase::OversizedSparse,
        FileCase::CorruptMagic,
        FileCase::DimOverAlloc,
        FileCase::ValidWebp,
        FileCase::ValidJpeg,
    ] {
        choices.push(Choice::exact(WallpaperAction::DirectBridgeCall {
            file,
            destroy_immediately: false,
            unknown_target: false,
        }));
    }
    choices.push(Choice::exact(WallpaperAction::StopCompositor).weight(2));
    choices.push(Choice::exact(WallpaperAction::StartCompositor).weight(2));
    choices.push(Choice::exact(WallpaperAction::RestartCompositor).weight(2));
    choices.push(Choice::exact(WallpaperAction::ProbeSandboxGating).weight(2));
    choices.push(Choice::exact(WallpaperAction::ProbeBridgeV1).weight(2));
    choices.push(Choice::exact(WallpaperAction::ProbeControlledBridge).weight(2));
    choices.push(Choice::exact(WallpaperAction::ProbePersistedTargets).weight(2));
    choices.push(Choice::exact(WallpaperAction::ProbeDbusWire).weight(2));
    choices.push(Choice::exact(WallpaperAction::ProbeConcurrencyAndPinning).weight(2));
    choices
}
