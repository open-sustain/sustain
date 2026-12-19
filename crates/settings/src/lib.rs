// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

#![forbid(unsafe_code)]

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use directories::BaseDirs;
use serde::{Deserialize, Serialize};

pub use sustain_domain::{
    AnalysisSettings, Appearance, BackgroundJobsSettings, BackgroundResourceUsage, BpmRange,
    CdReadMode, DEFAULT_PLAYBACK_VOLUME_PERCENT, EncodingProfile, EncodingSettings,
    LibraryManagementMode, LibrarySettings, ListSize, OnlineSettings, PlaybackSettings,
    PlaylistFolderId, PlaylistId, PlaylistItem, ShuffleMode, SmartPlaylistId, SmartShuffleEntropy,
    UiSettings, UiSidebarSelection, UiWindowSize, UserSettings, ViewAs, VolumePercent,
};

pub type SettingsResult<T> = Result<T, SettingsError>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsError {
    ConfigDirectoryUnavailable,
    LoadFailed,
    SaveFailed,
    StoreUnavailable,
}

pub trait SettingsStore {
    fn load_settings(&self) -> SettingsResult<UserSettings>;
    fn save_settings(&self, settings: UserSettings) -> SettingsResult<()>;
}

#[derive(Debug)]
pub struct InMemorySettingsStore {
    settings: Mutex<UserSettings>,
}

impl InMemorySettingsStore {
    pub fn new(settings: UserSettings) -> Self {
        Self {
            settings: Mutex::new(settings),
        }
    }

    fn settings_guard(&self) -> SettingsResult<MutexGuard<'_, UserSettings>> {
        self.settings
            .lock()
            .map_err(|_| SettingsError::StoreUnavailable)
    }
}

impl Default for InMemorySettingsStore {
    fn default() -> Self {
        Self::new(UserSettings::default())
    }
}

impl SettingsStore for InMemorySettingsStore {
    fn load_settings(&self) -> SettingsResult<UserSettings> {
        Ok(self.settings_guard()?.clone())
    }

    fn save_settings(&self, settings: UserSettings) -> SettingsResult<()> {
        *self.settings_guard()? = settings;
        Ok(())
    }
}

#[derive(Debug)]
pub struct TomlSettingsStore {
    path: PathBuf,
}

/// Resolve the default XDG settings-file path Sustain reads from when no
/// explicit override is supplied: `<config_dir>/sustain/settings.toml`.
/// Returns `None` when the platform config directory cannot be derived
/// (no `XDG_CONFIG_HOME` and no `HOME`), mirroring
/// `sustain_library_store::default_database_path`. Exposed so the
/// application composition root can resolve, log, and override every
/// on-disk location in one place.
pub fn default_settings_path() -> Option<PathBuf> {
    Some(
        BaseDirs::new()?
            .config_dir()
            .join("sustain")
            .join("settings.toml"),
    )
}

impl TomlSettingsStore {
    pub fn open_default() -> SettingsResult<Self> {
        Ok(Self::new(
            default_settings_path().ok_or(SettingsError::ConfigDirectoryUnavailable)?,
        ))
    }

    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The document at [`Self::path`], or an empty one when there is no
    /// file. A file that does not parse fails: settings are only saved
    /// after they loaded, so another writer changed it since, and a save
    /// would erase that change.
    fn document_on_disk(&self) -> SettingsResult<SettingsDocument> {
        match fs::read_to_string(&self.path) {
            Ok(document) => toml::from_str(&document).map_err(|_| SettingsError::SaveFailed),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(SettingsDocument::default())
            }
            Err(_) => Err(SettingsError::SaveFailed),
        }
    }
}

impl SettingsStore for TomlSettingsStore {
    fn load_settings(&self) -> SettingsResult<UserSettings> {
        if !self.path.exists() {
            return Ok(UserSettings::default());
        }

        let document = fs::read_to_string(&self.path).map_err(|_| SettingsError::LoadFailed)?;
        toml::from_str::<SettingsDocument>(&document)
            .map(SettingsDocument::into_settings)
            .map_err(|_| SettingsError::LoadFailed)
    }

    fn save_settings(&self, settings: UserSettings) -> SettingsResult<()> {
        let document = SettingsDocument::from_settings(settings, self.document_on_disk()?);
        let serialized =
            toml::to_string_pretty(&document).map_err(|_| SettingsError::SaveFailed)?;
        atomic_replace(&self.path, |file| file.write_all(serialized.as_bytes()))
            .map_err(|_| SettingsError::SaveFailed)
    }
}

/// Atomically replace the file at `path` with the bytes produced by
/// `write_body`, so a crash, disk-full condition, or I/O error can never
/// truncate or corrupt the previous file. `settings.toml` carries the
/// library path and every preference, and a partial write would turn the
/// next launch's load into a hard failure rather than a recoverable prior
/// version.
///
/// The bytes land in an exclusive sibling temp file that is flushed and
/// `sync_all`'d, renamed over the destination (the atomic publish step),
/// and finally made durable by an fsync of the containing directory. A
/// failure before rename removes the owned temp file and leaves the prior
/// file untouched. Once rename succeeds, the new bytes are visible; a
/// subsequent directory-sync failure means publication durability is
/// uncertain and cannot be rolled back safely.
fn atomic_replace(
    path: &Path,
    write_body: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<(), AtomicReplaceError> {
    let parent = path.parent().ok_or_else(|| {
        AtomicReplaceError::BeforePublication(io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings path has no parent directory",
        ))
    })?;
    fs::create_dir_all(parent).map_err(AtomicReplaceError::BeforePublication)?;

    let (temp_path, mut file) = create_temporary_sibling_file(|| temporary_sibling_path(path))?;
    let write_result = (|| -> io::Result<()> {
        // The replacement keeps the mode of the file it replaces: a user who
        // made their settings private keeps them private.
        match fs::metadata(path) {
            Ok(existing) => file.set_permissions(existing.permissions())?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        write_body(&mut file)?;
        file.flush()?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(AtomicReplaceError::BeforePublication(error));
    }

    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(AtomicReplaceError::BeforePublication(error));
    }

    // fsync the directory so the rename itself is durable: without it a
    // crash right after `rename` could lose the directory entry update and
    // leave neither the old nor the new inode reachable.
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(AtomicReplaceError::PublicationDurabilityUncertain)
}

#[derive(Debug)]
enum AtomicReplaceError {
    /// The prior pathname is still intact. Any staging pathname created by
    /// this process has been removed best-effort.
    BeforePublication(io::Error),
    /// Rename published the replacement, but syncing the containing
    /// directory failed. The visible bytes are new while crash durability
    /// is unknown; attempting rollback would only add another unsafe
    /// namespace mutation.
    PublicationDurabilityUncertain(io::Error),
}

impl std::fmt::Display for AtomicReplaceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforePublication(error) => write!(formatter, "before publication: {error}"),
            Self::PublicationDurabilityUncertain(error) => {
                write!(formatter, "publication durability uncertain: {error}")
            }
        }
    }
}

impl std::error::Error for AtomicReplaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BeforePublication(error) | Self::PublicationDurabilityUncertain(error) => {
                Some(error)
            }
        }
    }
}

/// Create an exclusive sibling temp file, retrying name collisions without
/// deleting entries this process does not own.
fn create_temporary_sibling_file(
    mut next_path: impl FnMut() -> PathBuf,
) -> Result<(PathBuf, File), AtomicReplaceError> {
    const MAX_ATTEMPTS: usize = 100;

    for _ in 0..MAX_ATTEMPTS {
        let temp_path = next_path();
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((temp_path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(AtomicReplaceError::BeforePublication(error)),
        }
    }

    Err(AtomicReplaceError::BeforePublication(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate an exclusive settings staging file",
    )))
}

/// A hidden, process-unique sibling of `path` to stage an atomic write in.
/// The pid, a monotonic-ish nanosecond stamp, and a process-local counter
/// together make collisions unlikely. `create_new` in
/// [`create_temporary_sibling_file`] is the hard guard, and collisions are
/// retried without deleting the pre-existing entry.
fn temporary_sibling_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings".to_owned());
    let temp_name = format!(".{file_name}.{}.{nanos}.{sequence}.tmp", std::process::id());
    match path.parent() {
        Some(parent) => parent.join(temp_name),
        None => PathBuf::from(temp_name),
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct SettingsDocument {
    /// Sections and top-level keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    #[serde(default)]
    library: LibrarySettingsDocument,
    #[serde(default)]
    playback: PlaybackSettingsDocument,
    #[serde(default)]
    ui: UiSettingsDocument,
    #[serde(default)]
    analysis: AnalysisSettingsDocument,
    #[serde(default)]
    online: OnlineSettingsDocument,
    #[serde(default)]
    background_jobs: BackgroundJobsSettingsDocument,
    #[serde(default)]
    encoding: EncodingSettingsDocument,
}

#[derive(Debug, Deserialize, Serialize)]
struct LibrarySettingsDocument {
    /// Keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    path: Option<PathBuf>,
    #[serde(default)]
    management_mode: LibraryManagementModeDocument,
    #[serde(default = "default_honor_sort_tags")]
    honor_sort_tags: bool,
    #[serde(default)]
    show_track_checkboxes: bool,
}

impl Default for LibrarySettingsDocument {
    fn default() -> Self {
        Self {
            unknown: toml::Table::new(),
            path: None,
            management_mode: LibraryManagementModeDocument::default(),
            honor_sort_tags: default_honor_sort_tags(),
            show_track_checkboxes: false,
        }
    }
}

fn default_honor_sort_tags() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize)]
struct PlaybackSettingsDocument {
    /// Keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    /// Percent (0..=100). Defaults to [`DEFAULT_PLAYBACK_VOLUME_PERCENT`]
    /// when absent from disk, and is clamped on read so a hand-edited TOML
    /// with an out-of-range value can never crash the app at startup.
    #[serde(default = "default_volume_percent")]
    volume_percent: u8,
    #[serde(default)]
    shuffle_mode: ShuffleModeDocument,
    #[serde(default)]
    smart_shuffle_entropy: SmartShuffleEntropyDocument,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ShuffleModeDocument {
    #[default]
    Off,
    Pure,
    Smart,
}

impl ShuffleModeDocument {
    fn from_domain(mode: ShuffleMode) -> Self {
        match mode {
            ShuffleMode::Off => Self::Off,
            ShuffleMode::Pure => Self::Pure,
            ShuffleMode::Smart => Self::Smart,
        }
    }

    fn into_domain(self) -> ShuffleMode {
        match self {
            Self::Off => ShuffleMode::Off,
            Self::Pure => ShuffleMode::Pure,
            Self::Smart => ShuffleMode::Smart,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SmartShuffleEntropyDocument {
    Focused,
    #[default]
    Balanced,
    Adventurous,
}

impl SmartShuffleEntropyDocument {
    fn from_domain(value: SmartShuffleEntropy) -> Self {
        match value {
            SmartShuffleEntropy::Focused => Self::Focused,
            SmartShuffleEntropy::Balanced => Self::Balanced,
            SmartShuffleEntropy::Adventurous => Self::Adventurous,
        }
    }

    fn into_domain(self) -> SmartShuffleEntropy {
        match self {
            Self::Focused => SmartShuffleEntropy::Focused,
            Self::Balanced => SmartShuffleEntropy::Balanced,
            Self::Adventurous => SmartShuffleEntropy::Adventurous,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct UiSettingsDocument {
    /// Keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    #[serde(default)]
    appearance: AppearanceDocument,
    #[serde(default)]
    search_text: String,
    #[serde(default)]
    sidebar_selection: UiSidebarSelectionDocument,
    #[serde(default)]
    music_view_as: ViewAsDocument,
    #[serde(default)]
    playlists_view_as: ViewAsDocument,
    #[serde(default = "default_artists_view_as")]
    artists_view_as: ViewAsDocument,
    #[serde(default)]
    sidebar_collapsed: bool,
    #[serde(default)]
    sidebar_width: Option<u32>,
    #[serde(default)]
    artist_list_width: Option<u32>,
    #[serde(default)]
    library_section_collapsed: bool,
    #[serde(default)]
    playlists_section_collapsed: bool,
    #[serde(default)]
    collapsed_playlist_folders: Vec<i64>,
    #[serde(default = "default_view_visible")]
    sidebar_show_artists: bool,
    #[serde(default = "default_view_visible")]
    sidebar_show_duplicates: bool,
    #[serde(default = "default_view_visible")]
    sidebar_show_statistics: bool,
    #[serde(default = "default_view_visible")]
    sidebar_show_history: bool,
    #[serde(default = "default_view_visible")]
    sidebar_show_counts: bool,
    #[serde(default)]
    now_playing_waveform: bool,
    #[serde(default = "default_song_list_size")]
    song_list_size: ListSizeDocument,
    #[serde(default = "default_sidebar_size")]
    sidebar_size: ListSizeDocument,
    #[serde(default)]
    window_width: Option<u32>,
    #[serde(default)]
    window_height: Option<u32>,
    #[serde(default)]
    window_maximized: bool,
}

impl Default for UiSettingsDocument {
    fn default() -> Self {
        Self {
            unknown: toml::Table::new(),
            appearance: AppearanceDocument::default(),
            search_text: String::new(),
            sidebar_selection: UiSidebarSelectionDocument::default(),
            music_view_as: ViewAsDocument::default(),
            playlists_view_as: ViewAsDocument::default(),
            artists_view_as: default_artists_view_as(),
            sidebar_collapsed: false,
            sidebar_width: None,
            artist_list_width: None,
            library_section_collapsed: false,
            playlists_section_collapsed: false,
            collapsed_playlist_folders: Vec::new(),
            sidebar_show_artists: default_view_visible(),
            sidebar_show_duplicates: default_view_visible(),
            sidebar_show_statistics: default_view_visible(),
            sidebar_show_history: default_view_visible(),
            sidebar_show_counts: default_view_visible(),
            now_playing_waveform: false,
            song_list_size: default_song_list_size(),
            sidebar_size: default_sidebar_size(),
            window_width: None,
            window_height: None,
            window_maximized: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum AppearanceDocument {
    #[default]
    FollowSystem,
    Light,
    Dark,
}

impl AppearanceDocument {
    fn from_domain(appearance: Appearance) -> Self {
        match appearance {
            Appearance::FollowSystem => Self::FollowSystem,
            Appearance::Light => Self::Light,
            Appearance::Dark => Self::Dark,
        }
    }

    fn into_domain(self) -> Appearance {
        match self {
            Self::FollowSystem => Appearance::FollowSystem,
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ViewAsDocument {
    #[default]
    List,
    Albums,
    Carousel,
}

/// Artists showed albums before it could show a list.
fn default_artists_view_as() -> ViewAsDocument {
    ViewAsDocument::Albums
}

impl ViewAsDocument {
    fn from_domain(view_as: ViewAs) -> Self {
        match view_as {
            ViewAs::List => Self::List,
            ViewAs::Albums => Self::Albums,
            ViewAs::Carousel => Self::Carousel,
        }
    }

    fn into_domain(self) -> ViewAs {
        match self {
            Self::List => ViewAs::List,
            Self::Albums => ViewAs::Albums,
            Self::Carousel => ViewAs::Carousel,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ListSizeDocument {
    Small,
    Medium,
    Large,
}

impl ListSizeDocument {
    fn from_domain(size: ListSize) -> Self {
        match size {
            ListSize::Small => Self::Small,
            ListSize::Medium => Self::Medium,
            ListSize::Large => Self::Large,
        }
    }

    fn into_domain(self) -> ListSize {
        match self {
            Self::Small => ListSize::Small,
            Self::Medium => ListSize::Medium,
            Self::Large => ListSize::Large,
        }
    }
}

fn default_song_list_size() -> ListSizeDocument {
    ListSizeDocument::from_domain(UiSettings::default().song_list_size)
}

fn default_sidebar_size() -> ListSizeDocument {
    ListSizeDocument::from_domain(UiSettings::default().sidebar_size)
}

fn default_view_visible() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize)]
struct AnalysisSettingsDocument {
    /// Keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    #[serde(default)]
    bpm: bool,
    #[serde(default)]
    key: bool,
    #[serde(default)]
    audio: bool,
    #[serde(default = "default_min_bpm")]
    min_bpm: u16,
    #[serde(default = "default_max_bpm")]
    max_bpm: u16,
}

impl Default for AnalysisSettingsDocument {
    fn default() -> Self {
        Self {
            unknown: toml::Table::new(),
            bpm: false,
            key: false,
            audio: false,
            min_bpm: default_min_bpm(),
            max_bpm: default_max_bpm(),
        }
    }
}

fn default_min_bpm() -> u16 {
    BpmRange::default().min()
}

fn default_max_bpm() -> u16 {
    BpmRange::default().max()
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct OnlineSettingsDocument {
    /// Keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    #[serde(default)]
    artwork: bool,
    #[serde(default)]
    tags: bool,
    #[serde(default)]
    lyrics: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct BackgroundJobsSettingsDocument {
    /// Keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    #[serde(default)]
    resource_usage: BackgroundResourceUsageDocument,
    #[serde(default)]
    analyze_on_battery: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum BackgroundResourceUsageDocument {
    Innocuous,
    #[default]
    Balanced,
    Aggressive,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct EncodingSettingsDocument {
    /// Keys this build does not know, kept as they are (#360).
    #[serde(flatten)]
    unknown: toml::Table,
    /// Named `cd_profile` while only CD rips were encoded.
    #[serde(default, alias = "cd_profile")]
    profile: EncodingProfileDocument,
    #[serde(default)]
    cd_read_mode: CdReadModeDocument,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum EncodingProfileDocument {
    #[default]
    Flac,
    Mp3Cbr256,
    Mp3Cbr320,
}

impl EncodingProfileDocument {
    fn from_domain(profile: EncodingProfile) -> Self {
        match profile {
            EncodingProfile::Flac => Self::Flac,
            EncodingProfile::Mp3Cbr256 => Self::Mp3Cbr256,
            EncodingProfile::Mp3Cbr320 => Self::Mp3Cbr320,
        }
    }

    fn into_domain(self) -> EncodingProfile {
        match self {
            Self::Flac => EncodingProfile::Flac,
            Self::Mp3Cbr256 => EncodingProfile::Mp3Cbr256,
            Self::Mp3Cbr320 => EncodingProfile::Mp3Cbr320,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CdReadModeDocument {
    Fast,
    #[default]
    Balanced,
    Paranoid,
}

impl CdReadModeDocument {
    fn from_domain(mode: CdReadMode) -> Self {
        match mode {
            CdReadMode::Fast => Self::Fast,
            CdReadMode::Balanced => Self::Balanced,
            CdReadMode::Paranoid => Self::Paranoid,
        }
    }

    fn into_domain(self) -> CdReadMode {
        match self {
            Self::Fast => CdReadMode::Fast,
            Self::Balanced => CdReadMode::Balanced,
            Self::Paranoid => CdReadMode::Paranoid,
        }
    }
}

impl Default for PlaybackSettingsDocument {
    fn default() -> Self {
        Self {
            unknown: toml::Table::new(),
            volume_percent: DEFAULT_PLAYBACK_VOLUME_PERCENT,
            shuffle_mode: ShuffleModeDocument::default(),
            smart_shuffle_entropy: SmartShuffleEntropyDocument::default(),
        }
    }
}

fn default_volume_percent() -> u8 {
    DEFAULT_PLAYBACK_VOLUME_PERCENT
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum LibraryManagementModeDocument {
    #[default]
    ReferenceFilesInPlace,
    CopyAddedFilesIntoLibrary,
}

/// Persisted form of [`UiSidebarSelection`]. Serialised as a tagged
/// table with a `kind` discriminant; playlist-typed selections carry
/// the numeric id under `id`. Unknown or missing tables fall back to
/// the default Music selection on load.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
enum UiSidebarSelectionDocument {
    /// Also what a file from before Music showed the library as albums
    /// (#464) selected for the Albums row.
    #[default]
    #[serde(alias = "albums")]
    Music,
    Artists,
    Statistics,
    Playlist(i64),
    SmartPlaylist(i64),
    Folder(i64),
}

impl SettingsDocument {
    /// `previous`, the document on disk, holding `settings`: each value
    /// the model owns is the model's, and what `previous` holds that this
    /// build does not know stays as it is.
    fn from_settings(settings: UserSettings, previous: Self) -> Self {
        Self {
            unknown: previous.unknown,
            library: LibrarySettingsDocument {
                unknown: previous.library.unknown,
                path: settings.library.path,
                management_mode: LibraryManagementModeDocument::from_domain(
                    settings.library.management_mode,
                ),
                honor_sort_tags: settings.library.honor_sort_tags,
                show_track_checkboxes: settings.library.show_track_checkboxes,
            },
            playback: PlaybackSettingsDocument {
                unknown: previous.playback.unknown,
                volume_percent: settings.playback.volume.get(),
                shuffle_mode: ShuffleModeDocument::from_domain(settings.playback.shuffle_mode),
                smart_shuffle_entropy: SmartShuffleEntropyDocument::from_domain(
                    settings.playback.smart_shuffle_entropy,
                ),
            },
            ui: UiSettingsDocument {
                unknown: previous.ui.unknown,
                search_text: settings.ui.search_text,
                appearance: AppearanceDocument::from_domain(settings.ui.appearance),
                sidebar_selection: UiSidebarSelectionDocument::from_domain(
                    settings.ui.sidebar_selection,
                ),
                music_view_as: ViewAsDocument::from_domain(settings.ui.music_view_as),
                playlists_view_as: ViewAsDocument::from_domain(settings.ui.playlists_view_as),
                artists_view_as: ViewAsDocument::from_domain(settings.ui.artists_view_as),
                sidebar_collapsed: settings.ui.sidebar_collapsed,
                sidebar_width: settings.ui.sidebar_width,
                artist_list_width: settings.ui.artist_list_width,
                library_section_collapsed: settings.ui.library_section_collapsed,
                playlists_section_collapsed: settings.ui.playlists_section_collapsed,
                collapsed_playlist_folders: settings
                    .ui
                    .collapsed_playlist_folders
                    .iter()
                    .map(|id| id.get())
                    .collect(),
                sidebar_show_artists: settings.ui.sidebar_show_artists,
                sidebar_show_duplicates: settings.ui.sidebar_show_duplicates,
                sidebar_show_statistics: settings.ui.sidebar_show_statistics,
                sidebar_show_history: settings.ui.sidebar_show_history,
                sidebar_show_counts: settings.ui.sidebar_show_counts,
                now_playing_waveform: settings.ui.now_playing_waveform,
                song_list_size: ListSizeDocument::from_domain(settings.ui.song_list_size),
                sidebar_size: ListSizeDocument::from_domain(settings.ui.sidebar_size),
                window_width: settings.ui.window_size.map(|size| size.width),
                window_height: settings.ui.window_size.map(|size| size.height),
                window_maximized: settings.ui.window_maximized,
            },
            analysis: AnalysisSettingsDocument {
                unknown: previous.analysis.unknown,
                bpm: settings.analysis.bpm,
                key: settings.analysis.key,
                audio: settings.analysis.audio,
                min_bpm: settings.analysis.bpm_range.min(),
                max_bpm: settings.analysis.bpm_range.max(),
            },
            online: OnlineSettingsDocument {
                unknown: previous.online.unknown,
                artwork: settings.online.artwork,
                tags: settings.online.tags,
                lyrics: settings.online.lyrics,
            },
            background_jobs: BackgroundJobsSettingsDocument {
                unknown: previous.background_jobs.unknown,
                resource_usage: BackgroundResourceUsageDocument::from_domain(
                    settings.background_jobs.resource_usage,
                ),
                analyze_on_battery: settings.background_jobs.analyze_on_battery,
            },
            encoding: EncodingSettingsDocument {
                unknown: previous.encoding.unknown,
                profile: EncodingProfileDocument::from_domain(settings.encoding.profile),
                cd_read_mode: CdReadModeDocument::from_domain(settings.encoding.cd_read_mode),
            },
        }
    }

    fn into_settings(self) -> UserSettings {
        UserSettings {
            library: LibrarySettings {
                path: self.library.path,
                management_mode: self.library.management_mode.into_domain(),
                honor_sort_tags: self.library.honor_sort_tags,
                show_track_checkboxes: self.library.show_track_checkboxes,
            },
            playback: PlaybackSettings {
                volume: VolumePercent::from_clamped(self.playback.volume_percent),
                shuffle_mode: self.playback.shuffle_mode.into_domain(),
                smart_shuffle_entropy: self.playback.smart_shuffle_entropy.into_domain(),
            },
            ui: UiSettings {
                appearance: self.ui.appearance.into_domain(),
                search_text: self.ui.search_text,
                sidebar_selection: self.ui.sidebar_selection.into_domain(),
                music_view_as: self.ui.music_view_as.into_domain(),
                playlists_view_as: self.ui.playlists_view_as.into_domain(),
                artists_view_as: self.ui.artists_view_as.into_domain(),
                sidebar_collapsed: self.ui.sidebar_collapsed,
                sidebar_width: self.ui.sidebar_width,
                artist_list_width: self.ui.artist_list_width,
                library_section_collapsed: self.ui.library_section_collapsed,
                playlists_section_collapsed: self.ui.playlists_section_collapsed,
                collapsed_playlist_folders: self
                    .ui
                    .collapsed_playlist_folders
                    .into_iter()
                    .filter_map(PlaylistFolderId::new)
                    .collect(),
                sidebar_show_artists: self.ui.sidebar_show_artists,
                sidebar_show_duplicates: self.ui.sidebar_show_duplicates,
                sidebar_show_statistics: self.ui.sidebar_show_statistics,
                sidebar_show_history: self.ui.sidebar_show_history,
                sidebar_show_counts: self.ui.sidebar_show_counts,
                now_playing_waveform: self.ui.now_playing_waveform,
                song_list_size: self.ui.song_list_size.into_domain(),
                sidebar_size: self.ui.sidebar_size.into_domain(),
                // A size is restored only whole and positive; anything
                // else falls back to the default size.
                window_size: match (self.ui.window_width, self.ui.window_height) {
                    (Some(width @ 1..), Some(height @ 1..)) => Some(UiWindowSize { width, height }),
                    _ => None,
                },
                window_maximized: self.ui.window_maximized,
            },
            // Normalize on load so a hand-edited config with
            // `audio = true, bpm = false` reaches the runtime as the
            // valid all-on state — `audio` always implies bpm + key.
            // `BpmRange::new` likewise repairs an out-of-range or
            // inverted hand-edited window into a valid one.
            analysis: AnalysisSettings {
                bpm: self.analysis.bpm,
                key: self.analysis.key,
                audio: self.analysis.audio,
                bpm_range: BpmRange::new(self.analysis.min_bpm, self.analysis.max_bpm),
            }
            .normalized(),
            online: OnlineSettings {
                artwork: self.online.artwork,
                tags: self.online.tags,
                lyrics: self.online.lyrics,
            },
            background_jobs: BackgroundJobsSettings {
                resource_usage: self.background_jobs.resource_usage.into_domain(),
                analyze_on_battery: self.background_jobs.analyze_on_battery,
            },
            encoding: EncodingSettings {
                profile: self.encoding.profile.into_domain(),
                cd_read_mode: self.encoding.cd_read_mode.into_domain(),
            },
        }
    }
}

impl BackgroundResourceUsageDocument {
    fn from_domain(usage: BackgroundResourceUsage) -> Self {
        match usage {
            BackgroundResourceUsage::Innocuous => Self::Innocuous,
            BackgroundResourceUsage::Balanced => Self::Balanced,
            BackgroundResourceUsage::Aggressive => Self::Aggressive,
        }
    }

    fn into_domain(self) -> BackgroundResourceUsage {
        match self {
            Self::Innocuous => BackgroundResourceUsage::Innocuous,
            Self::Balanced => BackgroundResourceUsage::Balanced,
            Self::Aggressive => BackgroundResourceUsage::Aggressive,
        }
    }
}

impl LibraryManagementModeDocument {
    fn from_domain(mode: LibraryManagementMode) -> Self {
        match mode {
            LibraryManagementMode::ReferenceFilesInPlace => Self::ReferenceFilesInPlace,
            LibraryManagementMode::CopyAddedFilesIntoLibrary => Self::CopyAddedFilesIntoLibrary,
        }
    }

    fn into_domain(self) -> LibraryManagementMode {
        match self {
            Self::ReferenceFilesInPlace => LibraryManagementMode::ReferenceFilesInPlace,
            Self::CopyAddedFilesIntoLibrary => LibraryManagementMode::CopyAddedFilesIntoLibrary,
        }
    }
}

impl UiSidebarSelectionDocument {
    fn from_domain(selection: UiSidebarSelection) -> Self {
        match selection {
            UiSidebarSelection::Music => Self::Music,
            UiSidebarSelection::Artists => Self::Artists,
            UiSidebarSelection::Statistics => Self::Statistics,
            UiSidebarSelection::Playlist(PlaylistItem::Playlist(id)) => Self::Playlist(id.get()),
            UiSidebarSelection::Playlist(PlaylistItem::SmartPlaylist(id)) => {
                Self::SmartPlaylist(id.get())
            }
            UiSidebarSelection::Playlist(PlaylistItem::Folder(id)) => Self::Folder(id.get()),
        }
    }

    /// Lossy in one direction: a persisted playlist/smart/folder id that
    /// no longer exists in the library (deleted between sessions) is
    /// silently demoted to the default Music selection rather than
    /// surfaced as an error. The caller has no UI affordance for "your
    /// last selection is gone" and falling back to Music is the same
    /// place a fresh install lands.
    fn into_domain(self) -> UiSidebarSelection {
        match self {
            Self::Music => UiSidebarSelection::Music,
            Self::Artists => UiSidebarSelection::Artists,
            Self::Statistics => UiSidebarSelection::Statistics,
            Self::Playlist(id) => PlaylistId::new(id)
                .map(PlaylistItem::Playlist)
                .map(UiSidebarSelection::Playlist)
                .unwrap_or_default(),
            Self::SmartPlaylist(id) => SmartPlaylistId::new(id)
                .map(PlaylistItem::SmartPlaylist)
                .map(UiSidebarSelection::Playlist)
                .unwrap_or_default(),
            Self::Folder(id) => PlaylistFolderId::new(id)
                .map(PlaylistItem::Folder)
                .map(UiSidebarSelection::Playlist)
                .unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{self, Write},
        path::{Path, PathBuf},
    };

    use super::{
        AnalysisSettings, Appearance, BackgroundJobsSettings, BackgroundResourceUsage, BpmRange,
        CdReadMode, DEFAULT_PLAYBACK_VOLUME_PERCENT, EncodingProfile, EncodingSettings,
        InMemorySettingsStore, LibraryManagementMode, ListSize, OnlineSettings, PlaylistFolderId,
        PlaylistId, PlaylistItem, SettingsStore, ShuffleMode, SmartShuffleEntropy,
        TomlSettingsStore, UiSettings, UiSidebarSelection, UiWindowSize, UserSettings, ViewAs,
        VolumePercent, atomic_replace, create_temporary_sibling_file,
    };

    #[test]
    fn in_memory_settings_store_defaults_to_no_library_path() {
        let store = InMemorySettingsStore::default();

        assert_eq!(store.load_settings(), Ok(UserSettings::default()));
    }

    #[test]
    fn in_memory_settings_store_saves_settings() {
        let store = InMemorySettingsStore::default();
        let settings = UserSettings::with_library_path(Some(PathBuf::from("/music")));

        assert_eq!(store.save_settings(settings.clone()), Ok(()));

        assert_eq!(store.load_settings(), Ok(settings));
    }

    #[test]
    fn toml_settings_store_defaults_when_file_is_missing() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);

        assert_eq!(store.load_settings(), Ok(UserSettings::default()));
    }

    #[test]
    fn toml_settings_store_saves_and_loads_library_path() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let mut settings = UserSettings::with_library_path(Some(PathBuf::from("/music")));
        settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;

        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        assert_eq!(store.load_settings(), Ok(settings));

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_round_trips_playback_volume() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let mut settings = UserSettings::default();
        settings.playback.volume = VolumePercent::from_clamped(37);

        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        assert_eq!(store.load_settings(), Ok(settings));

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_round_trips_playback_shuffle() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let mut settings = UserSettings::default();
        settings.playback.shuffle_mode = ShuffleMode::Smart;
        settings.playback.smart_shuffle_entropy = SmartShuffleEntropy::Adventurous;

        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        assert_eq!(store.load_settings(), Ok(settings));

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn a_save_keeps_the_keys_this_build_does_not_know() {
        let path = unique_settings_path();
        fs::create_dir_all(path.parent().expect("settings parent")).expect("create parent");
        fs::write(
            &path,
            "former = 1\n\
             [library]\npath = \"/music\"\n\
             [ui]\nview_mode = \"albums\"\nwindow_width = 800\nwindow_height = 600\n\
             [playback]\nshuffle_enabled = true\n\
             [future]\nflag = \"on\"\n",
        )
        .expect("write settings");
        let store = TomlSettingsStore::new(&path);
        let mut settings = store.load_settings().expect("load");

        // A value the model owns and clears leaves the file with it.
        settings.library.path = None;
        settings.ui.window_size = None;
        assert_eq!(store.save_settings(settings.clone()), Ok(()));

        let saved: toml::Table = toml::from_str(&fs::read_to_string(&path).expect("read"))
            .expect("parse saved settings");
        assert_eq!(saved["former"].as_integer(), Some(1));
        assert_eq!(saved["ui"]["view_mode"].as_str(), Some("albums"));
        assert_eq!(saved["playback"]["shuffle_enabled"].as_bool(), Some(true));
        assert_eq!(saved["future"]["flag"].as_str(), Some("on"));
        assert!(
            !saved["library"]
                .as_table()
                .expect("library")
                .contains_key("path")
        );
        assert!(
            !saved["ui"]
                .as_table()
                .expect("ui")
                .contains_key("window_width")
        );
        assert_eq!(store.load_settings(), Ok(settings));
        fs::remove_dir_all(
            path.parent()
                .and_then(Path::parent)
                .expect("test path has two parents"),
        )
        .expect("remove test settings directory");
    }

    #[test]
    fn a_save_over_a_file_changed_into_unparseable_text_leaves_it() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        assert_eq!(store.save_settings(UserSettings::default()), Ok(()));
        fs::write(&path, "[library\n").expect("break settings");

        assert_eq!(
            store.save_settings(UserSettings::default()),
            Err(super::SettingsError::SaveFailed)
        );
        assert_eq!(fs::read_to_string(&path).expect("read"), "[library\n");
        fs::remove_dir_all(
            path.parent()
                .and_then(Path::parent)
                .expect("test path has two parents"),
        )
        .expect("remove test settings directory");
    }

    #[test]
    fn loading_audio_without_bpm_key_normalizes_to_all_on() {
        // A hand-edited config that turns audio analysis on but leaves
        // bpm/key off (their default) is contradictory — audio yields
        // all three off one decode — so the loader normalizes it.
        let path = unique_settings_path();
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[analysis]\naudio = true\n").expect("write hand-edited config");

        let store = TomlSettingsStore::new(&path);
        let loaded = store.load_settings().expect("load settings");
        assert!(loaded.analysis.audio);
        assert!(loaded.analysis.bpm, "audio on must imply bpm on");
        assert!(loaded.analysis.key, "audio on must imply key on");
        assert_eq!(
            loaded.analysis.bpm_range,
            BpmRange::default(),
            "a section that omits the BPM range falls back to the preset"
        );

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn a_settings_file_older_than_the_list_sizes_loads_their_defaults() {
        let path = unique_settings_path();
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[ui]\nsidebar_collapsed = true\n").expect("write older config");

        let loaded = TomlSettingsStore::new(&path)
            .load_settings()
            .expect("load settings");
        assert!(loaded.ui.sidebar_collapsed);
        assert_eq!(loaded.ui.song_list_size, ListSize::Small);
        assert_eq!(loaded.ui.sidebar_size, ListSize::Medium);

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_round_trips_ui_state() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let settings = UserSettings {
            ui: UiSettings {
                appearance: Appearance::Dark,
                search_text: "radiohead".to_owned(),
                sidebar_selection: UiSidebarSelection::Playlist(PlaylistItem::Playlist(
                    PlaylistId::new(7).expect("positive playlist id"),
                )),
                music_view_as: ViewAs::Albums,
                playlists_view_as: ViewAs::Albums,
                artists_view_as: ViewAs::Carousel,
                sidebar_collapsed: true,
                sidebar_width: Some(248),
                artist_list_width: Some(320),
                library_section_collapsed: false,
                playlists_section_collapsed: true,
                collapsed_playlist_folders: vec![
                    PlaylistFolderId::new(2).expect("positive folder id"),
                    PlaylistFolderId::new(5).expect("positive folder id"),
                ],
                // Non-default values so the round-trip proves these
                // persist rather than silently falling back to defaults.
                sidebar_show_artists: false,
                sidebar_show_duplicates: false,
                sidebar_show_statistics: false,
                sidebar_show_history: false,
                sidebar_show_counts: false,
                now_playing_waveform: true,
                song_list_size: ListSize::Large,
                sidebar_size: ListSize::Small,
                window_size: Some(UiWindowSize {
                    width: 1440,
                    height: 900,
                }),
                window_maximized: true,
            },
            ..UserSettings::default()
        };

        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        assert_eq!(store.load_settings(), Ok(settings));

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_round_trips_the_artists_selection() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let mut settings = UserSettings::default();
        settings.ui.sidebar_selection = UiSidebarSelection::Artists;

        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        assert_eq!(store.load_settings(), Ok(settings));

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    /// Music took over the Albums row (#464): a file that selected it
    /// still loads, on Music.
    #[test]
    fn a_settings_file_that_selected_the_albums_row_loads_on_music() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[ui.sidebar_selection]\nkind = \"albums\"\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");
        assert_eq!(settings.ui.sidebar_selection, UiSidebarSelection::Music);
        assert_eq!(settings.ui.music_view_as, ViewAs::List);
        // Artists keeps showing albums until the user chooses a list.
        assert_eq!(settings.ui.artists_view_as, ViewAs::Albums);

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_defaults_volume_when_section_is_missing() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[library]\npath = \"/music\"\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");

        assert_eq!(
            settings.playback.volume,
            VolumePercent::from_clamped(DEFAULT_PLAYBACK_VOLUME_PERCENT)
        );

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_clamps_out_of_range_volume_on_load() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[playback]\nvolume_percent = 250\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");

        assert_eq!(settings.playback.volume, VolumePercent::from_clamped(100));

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_defaults_management_mode_when_missing() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[library]\npath = \"/music\"\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");

        assert_eq!(
            settings.library.management_mode,
            LibraryManagementMode::ReferenceFilesInPlace
        );

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_round_trips_analysis_and_online_toggles() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        // A valid combination that round-trips unchanged: audio off, so
        // the load-time normalization (audio ⇒ bpm + key) leaves these
        // exactly as written. The normalization itself is covered by
        // `loading_audio_without_bpm_key_normalizes_to_all_on`.
        let settings = UserSettings {
            analysis: AnalysisSettings {
                bpm: true,
                key: false,
                audio: false,
                // A non-preset, in-range window so the round-trip proves
                // the BPM range is persisted, not silently reset.
                bpm_range: BpmRange::new(60, 180),
            },
            online: OnlineSettings {
                artwork: true,
                tags: true,
                lyrics: false,
            },
            ..UserSettings::default()
        };

        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        assert_eq!(store.load_settings(), Ok(settings));

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_round_trips_background_jobs() {
        for (usage, analyze_on_battery) in [
            (BackgroundResourceUsage::Innocuous, true),
            (BackgroundResourceUsage::Balanced, false),
            (BackgroundResourceUsage::Aggressive, true),
        ] {
            let path = unique_settings_path();
            let store = TomlSettingsStore::new(&path);
            let settings = UserSettings {
                background_jobs: BackgroundJobsSettings {
                    resource_usage: usage,
                    analyze_on_battery,
                },
                ..UserSettings::default()
            };

            assert_eq!(store.save_settings(settings.clone()), Ok(()));
            assert_eq!(store.load_settings(), Ok(settings));

            let root = path
                .parent()
                .and_then(|parent| parent.parent())
                .expect("test path has two parents");
            fs::remove_dir_all(root).expect("remove test settings directory");
        }
    }

    #[test]
    fn toml_settings_store_round_trips_encoding_profile() {
        for profile in EncodingProfile::ALL {
            let path = unique_settings_path();
            let store = TomlSettingsStore::new(&path);
            let settings = UserSettings {
                encoding: EncodingSettings {
                    profile,
                    ..EncodingSettings::default()
                },
                ..UserSettings::default()
            };

            assert_eq!(store.save_settings(settings.clone()), Ok(()));
            assert_eq!(store.load_settings(), Ok(settings));

            let root = path
                .parent()
                .and_then(|parent| parent.parent())
                .expect("test path has two parents");
            fs::remove_dir_all(root).expect("remove test settings directory");
        }
    }

    #[test]
    fn toml_settings_store_round_trips_cd_read_mode() {
        for mode in CdReadMode::ALL {
            let path = unique_settings_path();
            let store = TomlSettingsStore::new(&path);
            let settings = UserSettings {
                encoding: EncodingSettings {
                    cd_read_mode: mode,
                    ..EncodingSettings::default()
                },
                ..UserSettings::default()
            };

            assert_eq!(store.save_settings(settings.clone()), Ok(()));
            assert_eq!(store.load_settings(), Ok(settings));

            let root = path
                .parent()
                .and_then(|parent| parent.parent())
                .expect("test path has two parents");
            fs::remove_dir_all(root).expect("remove test settings directory");
        }
    }

    #[test]
    fn toml_settings_store_defaults_encoding_to_flac_when_section_missing() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[library]\npath = \"/music\"\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");

        assert_eq!(
            settings.encoding,
            EncodingSettings::default(),
            "missing section must fall back to the FLAC default"
        );
        assert_eq!(settings.encoding.profile, EncodingProfile::Flac);
        assert_eq!(settings.encoding.cd_read_mode, CdReadMode::Balanced);

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    /// The profile was saved as `cd_profile` while it governed CD rips
    /// alone; a file from then keeps the chosen format.
    #[test]
    fn toml_settings_store_reads_the_encoding_profile_under_its_earlier_name() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[encoding]\ncd_profile = \"mp3_cbr320\"\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");
        assert_eq!(settings.encoding.profile, EncodingProfile::Mp3Cbr320);

        store.save_settings(settings).expect("save settings");
        let saved = fs::read_to_string(&path).expect("read settings");
        assert!(saved.contains("profile = \"mp3_cbr320\""), "{saved}");
        assert!(!saved.contains("cd_profile"), "{saved}");

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_defaults_background_jobs_when_section_missing() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[library]\npath = \"/music\"\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");

        assert_eq!(
            settings.background_jobs,
            BackgroundJobsSettings::default(),
            "missing section must fall back to Balanced default"
        );
        assert_eq!(
            settings.background_jobs.resource_usage,
            BackgroundResourceUsage::Balanced
        );

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_defaults_analysis_and_online_when_sections_missing() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        fs::create_dir_all(path.parent().expect("settings path has parent"))
            .expect("create settings dir");
        fs::write(&path, "[library]\npath = \"/music\"\n").expect("write settings");

        let settings = store.load_settings().expect("settings load");

        assert_eq!(settings.analysis, AnalysisSettings::default());
        assert_eq!(settings.online, OnlineSettings::default());

        let root = path
            .parent()
            .and_then(|parent| parent.parent())
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    #[test]
    fn toml_settings_store_save_publishes_durably_without_temp_litter() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let settings = UserSettings::with_library_path(Some(PathBuf::from("/music")));

        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        // A successful return means the bytes are published and loadable...
        assert_eq!(store.load_settings(), Ok(settings));
        // ...and the staging temp file is gone, not orphaned beside it.
        assert_no_temp_litter(&path);

        remove_settings_tree(&path);
    }

    #[test]
    fn atomic_replace_failure_preserves_previous_file() {
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let good = UserSettings::with_library_path(Some(PathBuf::from("/music")));
        assert_eq!(store.save_settings(good.clone()), Ok(()));
        let published = fs::read(&path).expect("read published settings");

        // A write that fails midway (disk full, I/O error) must not touch
        // the already-published file: the bytes go to the temp sibling,
        // which is discarded before the rename ever happens.
        let outcome = atomic_replace(&path, |file| {
            file.write_all(b"# corrupt partial settings\n")?;
            Err(io::Error::other("injected write failure"))
        });
        assert!(outcome.is_err(), "injected failure must propagate");

        let after_failure = fs::read(&path).expect("read settings after failed save");
        assert_eq!(
            published, after_failure,
            "a failed save must not truncate or replace the last valid file"
        );
        assert_eq!(store.load_settings(), Ok(good));
        assert_no_temp_litter(&path);

        remove_settings_tree(&path);
    }

    #[test]
    fn saving_keeps_the_mode_the_user_gave_the_settings_file() {
        use std::os::unix::fs::PermissionsExt;
        let path = unique_settings_path();
        let store = TomlSettingsStore::new(&path);
        let settings = UserSettings::with_library_path(Some(PathBuf::from("/music")));
        assert_eq!(store.save_settings(settings.clone()), Ok(()));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("restrict settings");

        assert_eq!(store.save_settings(settings), Ok(()));

        let mode = fs::metadata(&path)
            .expect("settings metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        remove_settings_tree(&path);
    }

    #[test]
    fn temporary_file_collision_is_retried_without_deleting_the_existing_entry() {
        let path = unique_settings_path();
        let parent = path.parent().expect("settings path has parent");
        fs::create_dir_all(parent).expect("create settings directory");
        let occupied = parent.join(".occupied.tmp");
        let available = parent.join(".available.tmp");
        fs::write(&occupied, b"belongs to another writer").expect("seed occupied temp path");
        let mut candidates = [occupied.clone(), available.clone()].into_iter();

        let (created_path, file) = create_temporary_sibling_file(|| {
            candidates.next().expect("enough temp-path candidates")
        })
        .expect("retry occupied temp path");
        drop(file);

        assert_eq!(created_path, available);
        assert_eq!(
            fs::read(&occupied).expect("occupied path survives"),
            b"belongs to another writer"
        );
        fs::remove_file(created_path).expect("remove created temp path");
        remove_settings_tree(&path);
    }

    fn assert_no_temp_litter(settings_path: &Path) {
        let dir = settings_path.parent().expect("settings path has parent");
        for entry in fs::read_dir(dir).expect("read settings directory") {
            let name = entry.expect("settings directory entry").file_name();
            assert!(
                !name.to_string_lossy().ends_with(".tmp"),
                "atomic write left a temp file behind: {}",
                name.to_string_lossy()
            );
        }
    }

    fn remove_settings_tree(path: &Path) {
        let root = path
            .parent()
            .and_then(Path::parent)
            .expect("test path has two parents");
        fs::remove_dir_all(root).expect("remove test settings directory");
    }

    fn unique_settings_path() -> PathBuf {
        // The process id and a monotonic process-wide counter, not the
        // wall clock: two tests running in parallel can read
        // `SystemTime::now()` at the same instant, collide on the
        // directory, and one's teardown (`remove_dir_all`) then nukes the
        // other's dir mid-write. The counter separates the tests of one
        // run, the process id separates concurrent runs.
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique_suffix = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!(
                "sustain_settings_test_{}_{unique_suffix}",
                std::process::id()
            ))
            .join("sustain")
            .join("settings.toml")
    }
}
