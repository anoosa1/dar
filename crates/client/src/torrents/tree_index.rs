//! Pure-Rust, zero-lag DFS File Tree Index for Dar Torrents.
//!
//! Pre-computes contiguous DFS file slices (`dfs_start..dfs_end`) per folder so tri-state folder
//! toggles, `Only` subtree selection, multi-token + `!exclude` search, category filtering,
//! Shift+Click range selection, and per-folder stats all execute in sub-millisecond time even on
//! torrents with thousands of files and deep folder hierarchies.

use std::collections::{HashMap, HashSet};

use crate::torrents::model::{ParsedFileTuple, TorrentFileTuple};

/// Coarse file type classification used for filter chips and `FileTile` styling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileCategory {
    Video,
    Audio,
    Sub,
    Doc,
    Img,
    Other,
}

impl FileCategory {
    /// Classifies a filename by its extension (ASCII case-insensitive).
    pub fn from_filename(name: &str) -> Self {
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "mkv" | "mp4" | "webm" | "mov" | "avi" | "m4v" | "ts" | "m2ts" | "wmv" | "flv"
            | "ogv" => Self::Video,
            "flac" | "mp3" | "opus" | "ogg" | "wav" | "m4a" | "aac" | "alac" | "wma" | "aiff"
            | "dsf" => Self::Audio,
            "srt" | "vtt" | "ass" | "ssa" | "sub" | "idx" | "sup" => Self::Sub,
            "pdf" | "epub" | "mobi" | "azw3" | "djvu" | "md" | "txt" | "nfo" | "rtf" | "doc"
            | "docx" | "odt" | "cbz" | "cbr" | "html" | "htm" | "csv" | "json" | "xml" => Self::Doc,
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "svg" | "bmp" | "tif" | "tiff"
            | "heic" | "jxl" => Self::Img,
            _ => Self::Other,
        }
    }

    /// CSS class for `.torrents-ftile` styling in `torrents.css`.
    pub const fn css_class(self) -> &'static str {
        match self {
            Self::Video => "ft-video",
            Self::Audio => "ft-audio",
            Self::Sub => "ft-sub",
            Self::Doc => "ft-doc",
            Self::Img => "ft-img",
            Self::Other => "ft-other",
        }
    }

    /// Short uppercase badge text for compact tile badges.
    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Video => "VID",
            Self::Audio => "AUD",
            Self::Sub => "SUB",
            Self::Doc => "DOC",
            Self::Img => "IMG",
            Self::Other => "BIN",
        }
    }
}

/// Filter chip selection over `FileCategory`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileCategoryFilter {
    #[default]
    All,
    Video,
    Audio,
    Sub,
    Doc,
    Img,
    Other,
}

impl FileCategoryFilter {
    pub const ALL_VARIANTS: [Self; 7] = [
        Self::All,
        Self::Video,
        Self::Audio,
        Self::Sub,
        Self::Doc,
        Self::Img,
        Self::Other,
    ];

    pub const fn matches(self, cat: FileCategory) -> bool {
        match self {
            Self::All => true,
            Self::Video => matches!(cat, FileCategory::Video),
            Self::Audio => matches!(cat, FileCategory::Audio),
            Self::Sub => matches!(cat, FileCategory::Sub),
            Self::Doc => matches!(cat, FileCategory::Doc),
            Self::Img => matches!(cat, FileCategory::Img),
            Self::Other => matches!(cat, FileCategory::Other),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Sub => "Subtitles",
            Self::Doc => "Docs",
            Self::Img => "Images",
            Self::Other => "Other",
        }
    }
}

/// Tri-state checkbox state for folders and bulk toggles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckState {
    #[default]
    None,
    Partial,
    All,
}

impl CheckState {
    /// Matches `data-state="all"|"partial"|"none"` in `torrents.css`.
    pub const fn as_attr(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Partial => "partial",
            Self::All => "all",
        }
    }
}

/// Display mode of the virtualized file tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TreeViewMode {
    #[default]
    Tree,
    Flat,
    SelectedOnly,
}

/// Sort order applied to sibling folders and files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TreeSort {
    #[default]
    NameAsc,
    NameDesc,
    SizeDesc,
    SizeAsc,
}

/// One folder in the normalized DFS hierarchy (index `0` is always the virtual root `""`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderNode {
    pub idx: usize,
    pub path: String,
    pub name: String,
    pub lower_name: String,
    pub lower_path: String,
    pub depth: usize,
    pub parent_idx: Option<usize>,
    pub children_dirs: Vec<usize>,
    pub direct_files: Vec<usize>,
    pub dfs_start: usize,
    pub dfs_end: usize,
    pub total_size: u64,
}

impl FolderNode {
    /// Total number of descendant files in this folder's subtree.
    pub const fn file_count(&self) -> usize {
        self.dfs_end.saturating_sub(self.dfs_start)
    }
}

/// One file entry indexed by its original 0-based torrent file index (`file_idx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileNode {
    pub file_idx: usize,
    pub folder_idx: usize,
    pub name: String,
    pub lower_name: String,
    pub full_path: String,
    pub lower_path: String,
    pub size: u64,
    pub category: FileCategory,
}

/// Live computed statistics for one folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderStats {
    pub selected_count: usize,
    pub total_count: usize,
    pub selected_bytes: u64,
    pub total_size: u64,
    pub downloaded_bytes: u64,
    pub committed_count: usize,
    pub check_state: CheckState,
    pub progress_pct: u8,
    pub all_in_files: bool,
}

/// Total file counts across each `FileCategory` for filter chips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CategoryCounts {
    pub all: usize,
    pub video: usize,
    pub audio: usize,
    pub sub: usize,
    pub doc: usize,
    pub img: usize,
    pub other: usize,
}

impl CategoryCounts {
    pub const fn get(&self, filter: FileCategoryFilter) -> usize {
        match filter {
            FileCategoryFilter::All => self.all,
            FileCategoryFilter::Video => self.video,
            FileCategoryFilter::Audio => self.audio,
            FileCategoryFilter::Sub => self.sub,
            FileCategoryFilter::Doc => self.doc,
            FileCategoryFilter::Img => self.img,
            FileCategoryFilter::Other => self.other,
        }
    }
}

/// Aggregate selection, dirty-diff, and per-folder stats returned by `TorrentTreeIndex::compute_stats`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeStats {
    pub folders: Vec<FolderStats>,
    pub selected_files: usize,
    pub selected_bytes: u64,
    pub dirty_count: usize,
    pub dirty_bytes_delta: i64,
    pub categories: CategoryCounts,
}

/// Parsed multi-token AND + `!exclude` search query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub pos_tokens: Vec<String>,
    pub neg_tokens: Vec<String>,
}

impl SearchQuery {
    pub fn is_empty(&self) -> bool {
        self.pos_tokens.is_empty() && self.neg_tokens.is_empty()
    }

    /// Returns true if `lower_haystack` contains every positive token and no negative token.
    pub fn matches_lower(&self, lower_haystack: &str) -> bool {
        for tok in &self.pos_tokens {
            if !lower_haystack.contains(tok.as_str()) {
                return false;
            }
        }
        for tok in &self.neg_tokens {
            if lower_haystack.contains(tok.as_str()) {
                return false;
            }
        }
        true
    }
}

/// Parses whitespace-separated tokens into positive AND terms and `!exclude` negated terms.
pub fn parse_query(raw: &str) -> SearchQuery {
    let mut pos_tokens = Vec::new();
    let mut neg_tokens = Vec::new();
    for piece in raw.split_whitespace() {
        let lower = piece.to_lowercase();
        if let Some(rest) = lower.strip_prefix('!') {
            if !rest.is_empty() {
                neg_tokens.push(rest.to_owned());
            }
        } else if !lower.is_empty() {
            pos_tokens.push(lower);
        }
    }
    SearchQuery {
        pos_tokens,
        neg_tokens,
    }
}

/// Splits `text` into contiguous `(segment, is_highlighted)` spans matching `pos_tokens`
/// case-insensitively without HTML injection, safely preserving UTF-8 char boundaries.
pub fn highlight_segments(text: &str, pos_tokens: &[String]) -> Vec<(String, bool)> {
    if text.is_empty() {
        return Vec::new();
    }
    if pos_tokens.is_empty() {
        return vec![(text.to_owned(), false)];
    }

    // Build a char-level lowercase string and a mapping back to original char indices so Unicode
    // case-folding (even multi-char expansions) never slices mid-UTF-8 or panics.
    let orig_chars: Vec<char> = text.chars().collect();
    let mut lower_buf = String::with_capacity(text.len());
    let mut byte_to_char: Vec<usize> = Vec::with_capacity(text.len());
    for (ci, ch) in orig_chars.iter().enumerate() {
        for lch in ch.to_lowercase() {
            let len = lch.len_utf8();
            lower_buf.push(lch);
            for _ in 0..len {
                byte_to_char.push(ci);
            }
        }
    }

    let mut marked = vec![false; orig_chars.len()];
    for tok in pos_tokens {
        if tok.is_empty() {
            continue;
        }
        let mut search_from = 0usize;
        while search_from <= lower_buf.len() {
            let Some(rel) = lower_buf[search_from..].find(tok.as_str()) else {
                break;
            };
            let match_start = search_from + rel;
            let match_end = match_start + tok.len();
            if match_start < byte_to_char.len() && match_end <= byte_to_char.len() {
                let first_c = byte_to_char[match_start];
                let last_c = byte_to_char[match_end.saturating_sub(1)];
                for slot in &mut marked[first_c..=last_c] {
                    *slot = true;
                }
            }
            // Advance by one char to allow overlapping token highlights safely.
            let step = lower_buf[match_start..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
            search_from = match_start + step;
        }
    }

    let mut out = Vec::new();
    let mut i = 0;
    while i < orig_chars.len() {
        let flag = marked[i];
        let mut j = i + 1;
        while j < orig_chars.len() && marked[j] == flag {
            j += 1;
        }
        let seg: String = orig_chars[i..j].iter().collect();
        out.push((seg, flag));
        i = j;
    }
    out
}

/// Identifies whether a projected virtual row is a folder or a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibleRowKind {
    Folder(usize),
    File(usize),
}

/// One row emitted into the fixed-height virtualized viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleRow {
    pub kind: VisibleRowKind,
    pub depth: usize,
}

/// Output of `TorrentTreeIndex::project_rows`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectedTree {
    pub visible_rows: Vec<VisibleRow>,
    pub matched_file_indices: Vec<usize>,
    pub matched_bytes: u64,
}

/// Contiguous DFS-indexed folder & file tree for fast virtualization and selective downloads.
#[derive(Clone, Debug, Default)]
pub struct TorrentTreeIndex {
    pub folders: Vec<FolderNode>,
    pub files: Vec<FileNode>,
    /// File indices laid out in DFS pre-order so every folder's subtree is a contiguous slice.
    pub dfs_file_indices: Vec<usize>,
    /// Bottom-up post-order folder traversal for O(N + F) stat aggregation.
    post_order_dirs: Vec<usize>,
    categories: CategoryCounts,
}

fn normalize_dir_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let parts: Vec<&str> = trimmed
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    parts.join("/")
}

impl TorrentTreeIndex {
    /// Builds an index from `(dirs, files)` tuples as returned by `POST /api/v1/torrents/parse`.
    pub fn build(dirs: &[String], files: &[ParsedFileTuple]) -> Self {
        let mut path_to_folder: HashMap<String, usize> = HashMap::new();
        let mut folders: Vec<FolderNode> = Vec::new();

        // Always create root folder at index 0.
        folders.push(FolderNode {
            idx: 0,
            path: String::new(),
            name: String::new(),
            lower_name: String::new(),
            lower_path: String::new(),
            depth: 0,
            parent_idx: None,
            children_dirs: Vec::new(),
            direct_files: Vec::new(),
            dfs_start: 0,
            dfs_end: 0,
            total_size: 0,
        });
        path_to_folder.insert(String::new(), 0);

        let ensure_folder = |norm_path: &str,
                             folders: &mut Vec<FolderNode>,
                             path_to_folder: &mut HashMap<String, usize>|
         -> usize {
            if let Some(&existing) = path_to_folder.get(norm_path) {
                return existing;
            }
            let mut cur_parent = 0usize;
            let mut accum = String::new();
            for (i, seg) in norm_path.split('/').enumerate() {
                if seg.is_empty() {
                    continue;
                }
                if !accum.is_empty() {
                    accum.push('/');
                }
                accum.push_str(seg);
                if let Some(&existing) = path_to_folder.get(&accum) {
                    cur_parent = existing;
                } else {
                    let idx = folders.len();
                    let lower_name = seg.to_lowercase();
                    let lower_path = accum.to_lowercase();
                    folders.push(FolderNode {
                        idx,
                        path: accum.clone(),
                        name: seg.to_owned(),
                        lower_name,
                        lower_path,
                        depth: i + 1,
                        parent_idx: Some(cur_parent),
                        children_dirs: Vec::new(),
                        direct_files: Vec::new(),
                        dfs_start: 0,
                        dfs_end: 0,
                        total_size: 0,
                    });
                    folders[cur_parent].children_dirs.push(idx);
                    path_to_folder.insert(accum.clone(), idx);
                    cur_parent = idx;
                }
            }
            cur_parent
        };

        let mut orig_to_folder: Vec<usize> = Vec::with_capacity(dirs.len());
        for raw_dir in dirs {
            let norm = normalize_dir_path(raw_dir);
            let fid = ensure_folder(&norm, &mut folders, &mut path_to_folder);
            orig_to_folder.push(fid);
        }

        let mut file_nodes: Vec<FileNode> = Vec::with_capacity(files.len());
        let mut categories = CategoryCounts {
            all: files.len(),
            ..CategoryCounts::default()
        };

        for (file_idx, (dir_idx, name, size)) in files.iter().enumerate() {
            let folder_idx = orig_to_folder
                .get(*dir_idx as usize)
                .copied()
                .unwrap_or(0);
            let dir_path = &folders[folder_idx].path;
            let full_path = if dir_path.is_empty() {
                name.clone()
            } else {
                format!("{dir_path}/{name}")
            };
            let lower_name = name.to_lowercase();
            let lower_path = full_path.to_lowercase();
            let category = FileCategory::from_filename(name);
            match category {
                FileCategory::Video => categories.video += 1,
                FileCategory::Audio => categories.audio += 1,
                FileCategory::Sub => categories.sub += 1,
                FileCategory::Doc => categories.doc += 1,
                FileCategory::Img => categories.img += 1,
                FileCategory::Other => categories.other += 1,
            }
            folders[folder_idx].direct_files.push(file_idx);
            file_nodes.push(FileNode {
                file_idx,
                folder_idx,
                name: name.clone(),
                lower_name,
                full_path,
                lower_path,
                size: *size,
                category,
            });
        }

        // Sort children folders and direct files alphabetically by lower_name for deterministic DFS order.
        let lower_folder_names: Vec<String> =
            folders.iter().map(|f| f.lower_name.clone()).collect();
        for folder in &mut folders {
            folder
                .children_dirs
                .sort_by(|&a, &b| lower_folder_names[a].cmp(&lower_folder_names[b]));
            folder
                .direct_files
                .sort_by(|&a, &b| file_nodes[a].lower_name.cmp(&file_nodes[b].lower_name));
        }

        // Iterative DFS to assign contiguous `dfs_start..dfs_end`, subtree `total_size`, and `post_order_dirs`.
        let mut dfs_file_indices = Vec::with_capacity(file_nodes.len());
        let mut post_order_dirs = Vec::with_capacity(folders.len());
        let mut stack: Vec<(usize, bool)> = vec![(0, false)];

        while let Some((fid, visited)) = stack.pop() {
            if !visited {
                folders[fid].dfs_start = dfs_file_indices.len();
                stack.push((fid, true));
                // Push children in reverse so they are popped in sorted order.
                for &child in folders[fid].children_dirs.iter().rev() {
                    stack.push((child, false));
                }
                for &fi in &folders[fid].direct_files {
                    dfs_file_indices.push(fi);
                }
            } else {
                folders[fid].dfs_end = dfs_file_indices.len();
                let mut total = 0u64;
                for &fi in &folders[fid].direct_files {
                    total = total.saturating_add(file_nodes[fi].size);
                }
                for &child in &folders[fid].children_dirs {
                    total = total.saturating_add(folders[child].total_size);
                }
                folders[fid].total_size = total;
                post_order_dirs.push(fid);
            }
        }

        Self {
            folders,
            files: file_nodes,
            dfs_file_indices,
            post_order_dirs,
            categories,
        }
    }

    /// Convenience builder from `GET /api/v1/torrents/:id/files` tuples.
    pub fn from_torrent_files(dirs: &[String], files: &[TorrentFileTuple]) -> Self {
        let parsed: Vec<ParsedFileTuple> = files
            .iter()
            .map(|(dir_idx, name, size, _, _)| (*dir_idx, name.clone(), *size))
            .collect();
        Self::build(dirs, &parsed)
    }

    /// Number of files in the torrent.
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Number of non-root subfolders in the torrent.
    pub fn subfolder_count(&self) -> usize {
        self.folders.len().saturating_sub(1)
    }

    /// Returns the file indices belonging to `folder_idx`'s entire subtree as a contiguous slice.
    pub fn folder_file_slice(&self, folder_idx: usize) -> &[usize] {
        let Some(folder) = self.folders.get(folder_idx) else {
            return &[];
        };
        &self.dfs_file_indices[folder.dfs_start..folder.dfs_end]
    }

    /// Computes O(N + F) per-folder tri-state stats, global selection totals, dirty diff, and category counts.
    pub fn compute_stats(
        &self,
        selected: &[bool],
        committed_selected: &[bool],
        downloaded: &[u64],
        committed_entry_ids: &[Option<String>],
    ) -> TreeStats {
        let n = self.files.len();
        let mut selected_files = 0usize;
        let mut selected_bytes = 0u64;
        let mut dirty_count = 0usize;
        let mut dirty_bytes_delta = 0i64;

        for fi in 0..n {
            let sel = selected.get(fi).copied().unwrap_or(false);
            let comm = committed_selected.get(fi).copied().unwrap_or(false);
            let sz = self.files[fi].size;
            if sel {
                selected_files += 1;
                selected_bytes = selected_bytes.saturating_add(sz);
            }
            if sel != comm {
                dirty_count += 1;
                let signed_sz = sz.min(i64::MAX as u64) as i64;
                if sel {
                    dirty_bytes_delta = dirty_bytes_delta.saturating_add(signed_sz);
                } else {
                    dirty_bytes_delta = dirty_bytes_delta.saturating_sub(signed_sz);
                }
            }
        }

        let mut folder_stats = vec![FolderStats::default(); self.folders.len()];
        for &fid in &self.post_order_dirs {
            let folder = &self.folders[fid];
            let mut sc = 0usize;
            let mut tc = 0usize;
            let mut sb = 0u64;
            let mut dl = 0u64;
            let mut committed = 0usize;

            for &fi in &folder.direct_files {
                tc += 1;
                let sz = self.files[fi].size;
                if selected.get(fi).copied().unwrap_or(false) {
                    sc += 1;
                    sb = sb.saturating_add(sz);
                }
                let file_dl = downloaded.get(fi).copied().unwrap_or(0).min(sz);
                dl = dl.saturating_add(file_dl);
                if committed_entry_ids
                    .get(fi)
                    .and_then(|opt| opt.as_ref())
                    .is_some()
                {
                    committed += 1;
                }
            }

            for &child in &folder.children_dirs {
                let cs = folder_stats[child];
                sc += cs.selected_count;
                tc += cs.total_count;
                sb = sb.saturating_add(cs.selected_bytes);
                dl = dl.saturating_add(cs.downloaded_bytes);
                committed += cs.committed_count;
            }

            let check_state = if tc == 0 || sc == 0 {
                CheckState::None
            } else if sc == tc {
                CheckState::All
            } else {
                CheckState::Partial
            };

            let progress_pct = if folder.total_size == 0 {
                if committed == tc && tc > 0 { 100 } else { 0 }
            } else {
                ((dl.min(folder.total_size) as u128 * 100) / folder.total_size as u128) as u8
            };

            folder_stats[fid] = FolderStats {
                selected_count: sc,
                total_count: tc,
                selected_bytes: sb,
                total_size: folder.total_size,
                downloaded_bytes: dl,
                committed_count: committed,
                check_state,
                progress_pct,
                all_in_files: tc > 0 && committed == tc,
            };
        }

        TreeStats {
            folders: folder_stats,
            selected_files,
            selected_bytes,
            dirty_count,
            dirty_bytes_delta,
            categories: self.categories,
        }
    }

    /// Projects the currently visible virtual rows under search, category, view mode, sort,
    /// folder scope, and expansion state.
    #[allow(clippy::too_many_arguments)]
    pub fn project_rows(
        &self,
        query: &SearchQuery,
        cat_filter: FileCategoryFilter,
        selected: &[bool],
        view_mode: TreeViewMode,
        sort: TreeSort,
        scope_folder: Option<usize>,
        expanded: &HashSet<usize>,
    ) -> ProjectedTree {
        if self.folders.is_empty() {
            return ProjectedTree::default();
        }
        let root_id = scope_folder
            .filter(|&fid| fid < self.folders.len())
            .unwrap_or(0);
        let scope_slice = self.folder_file_slice(root_id);

        let filter_active = !query.is_empty()
            || cat_filter != FileCategoryFilter::All
            || view_mode == TreeViewMode::SelectedOnly;

        let mut file_matched = vec![false; self.files.len()];
        let mut matched_file_indices = Vec::with_capacity(scope_slice.len());
        let mut matched_bytes = 0u64;

        for &fi in scope_slice {
            let file = &self.files[fi];
            if !cat_filter.matches(file.category) {
                continue;
            }
            if view_mode == TreeViewMode::SelectedOnly
                && !selected.get(fi).copied().unwrap_or(false)
            {
                continue;
            }
            if !query.is_empty() && !query.matches_lower(&file.lower_path) {
                continue;
            }
            file_matched[fi] = true;
            matched_file_indices.push(fi);
            matched_bytes = matched_bytes.saturating_add(file.size);
        }

        if view_mode == TreeViewMode::Flat {
            self.sort_file_indices(&mut matched_file_indices, sort);
            let visible_rows = matched_file_indices
                .iter()
                .map(|&fi| VisibleRow {
                    kind: VisibleRowKind::File(fi),
                    depth: 0,
                })
                .collect();
            return ProjectedTree {
                visible_rows,
                matched_file_indices,
                matched_bytes,
            };
        }

        // Compute which folders contain at least one matched file (O(N + F) bottom-up).
        let mut dir_has_match = vec![false; self.folders.len()];
        if filter_active {
            for &fid in &self.post_order_dirs {
                let folder = &self.folders[fid];
                let any_direct = folder.direct_files.iter().any(|&fi| file_matched[fi]);
                let any_child = folder.children_dirs.iter().any(|&ci| dir_has_match[ci]);
                dir_has_match[fid] = any_direct || any_child;
            }
        }

        let auto_expand = !query.is_empty() || cat_filter != FileCategoryFilter::All;
        let mut visible_rows = Vec::with_capacity(matched_file_indices.len().min(512));

        // Iterative pre-order walk starting from `root_id`.
        let mut stack: Vec<(VisibleRowKind, usize)> = Vec::new();
        self.push_folder_children(
            root_id,
            0,
            sort,
            filter_active,
            &dir_has_match,
            &file_matched,
            &mut stack,
        );

        while let Some((kind, depth)) = stack.pop() {
            visible_rows.push(VisibleRow { kind, depth });
            if let VisibleRowKind::Folder(fid) = kind {
                let is_open = auto_expand || expanded.contains(&fid);
                if is_open {
                    self.push_folder_children(
                        fid,
                        depth + 1,
                        sort,
                        filter_active,
                        &dir_has_match,
                        &file_matched,
                        &mut stack,
                    );
                }
            }
        }

        ProjectedTree {
            visible_rows,
            matched_file_indices,
            matched_bytes,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_folder_children(
        &self,
        fid: usize,
        child_depth: usize,
        sort: TreeSort,
        filter_active: bool,
        dir_has_match: &[bool],
        file_matched: &[bool],
        stack: &mut Vec<(VisibleRowKind, usize)>,
    ) {
        let folder = &self.folders[fid];

        let mut direct: Vec<usize> = folder
            .direct_files
            .iter()
            .copied()
            .filter(|&fi| file_matched[fi])
            .collect();
        self.sort_file_indices(&mut direct, sort);

        let mut subdirs: Vec<usize> = folder
            .children_dirs
            .iter()
            .copied()
            .filter(|&ci| !filter_active || dir_has_match[ci])
            .collect();
        self.sort_folder_indices(&mut subdirs, sort);

        // Push direct files first (in reverse) so folders pop before files in sorted order.
        for fi in direct.into_iter().rev() {
            stack.push((VisibleRowKind::File(fi), child_depth));
        }
        for ci in subdirs.into_iter().rev() {
            stack.push((VisibleRowKind::Folder(ci), child_depth));
        }
    }

    fn sort_file_indices(&self, indices: &mut [usize], sort: TreeSort) {
        match sort {
            TreeSort::NameAsc => {
                indices.sort_by(|&a, &b| self.files[a].lower_name.cmp(&self.files[b].lower_name));
            }
            TreeSort::NameDesc => {
                indices.sort_by(|&a, &b| self.files[b].lower_name.cmp(&self.files[a].lower_name));
            }
            TreeSort::SizeDesc => {
                indices.sort_by(|&a, &b| {
                    self.files[b]
                        .size
                        .cmp(&self.files[a].size)
                        .then_with(|| self.files[a].lower_name.cmp(&self.files[b].lower_name))
                });
            }
            TreeSort::SizeAsc => {
                indices.sort_by(|&a, &b| {
                    self.files[a]
                        .size
                        .cmp(&self.files[b].size)
                        .then_with(|| self.files[a].lower_name.cmp(&self.files[b].lower_name))
                });
            }
        }
    }

    fn sort_folder_indices(&self, indices: &mut [usize], sort: TreeSort) {
        match sort {
            TreeSort::NameAsc => {
                indices
                    .sort_by(|&a, &b| self.folders[a].lower_name.cmp(&self.folders[b].lower_name));
            }
            TreeSort::NameDesc => {
                indices
                    .sort_by(|&a, &b| self.folders[b].lower_name.cmp(&self.folders[a].lower_name));
            }
            TreeSort::SizeDesc => {
                indices.sort_by(|&a, &b| {
                    self.folders[b]
                        .total_size
                        .cmp(&self.folders[a].total_size)
                        .then_with(|| {
                            self.folders[a]
                                .lower_name
                                .cmp(&self.folders[b].lower_name)
                        })
                });
            }
            TreeSort::SizeAsc => {
                indices.sort_by(|&a, &b| {
                    self.folders[a]
                        .total_size
                        .cmp(&self.folders[b].total_size)
                        .then_with(|| {
                            self.folders[a]
                                .lower_name
                                .cmp(&self.folders[b].lower_name)
                        })
                });
            }
        }
    }

    /// Toggles every file in `folder_idx`'s subtree: deselects all if every file is selected,
    /// otherwise selects all. Returns the new selection value applied.
    pub fn toggle_folder(&self, folder_idx: usize, selected: &mut [bool]) -> bool {
        let slice = self.folder_file_slice(folder_idx);
        let all_selected = !slice.is_empty()
            && slice
                .iter()
                .all(|&fi| selected.get(fi).copied().unwrap_or(false));
        let target = !all_selected;
        self.set_folder_selected(folder_idx, target, selected);
        target
    }

    /// Sets every file in `folder_idx`'s subtree to `value`.
    pub fn set_folder_selected(&self, folder_idx: usize, value: bool, selected: &mut [bool]) {
        for &fi in self.folder_file_slice(folder_idx) {
            if let Some(slot) = selected.get_mut(fi) {
                *slot = value;
            }
        }
    }

    /// Selects ONLY the files inside `folder_idx`'s subtree and deselects everything else.
    pub fn set_only_folder(&self, folder_idx: usize, selected: &mut [bool]) {
        selected.fill(false);
        self.set_folder_selected(folder_idx, true, selected);
    }

    /// Applies Shift+Click range selection across `visible_rows[anchor_row..=target_row]`
    /// (order-independent), updating every visible file row in the range to `value`.
    pub fn toggle_range(
        &self,
        visible_rows: &[VisibleRow],
        anchor_row: usize,
        target_row: usize,
        value: bool,
        selected: &mut [bool],
    ) {
        if visible_rows.is_empty() {
            return;
        }
        let lo = anchor_row.min(target_row).min(visible_rows.len() - 1);
        let hi = anchor_row.max(target_row).min(visible_rows.len() - 1);
        for row in &visible_rows[lo..=hi] {
            if let VisibleRowKind::File(fi) = row.kind
                && let Some(slot) = selected.get_mut(fi)
            {
                *slot = value;
            }
        }
    }

    /// Bulk-updates an explicit list of file indices (e.g. `ProjectedTree::matched_file_indices`).
    pub fn set_indices(indices: &[usize], value: bool, selected: &mut [bool]) {
        for &fi in indices {
            if let Some(slot) = selected.get_mut(fi) {
                *slot = value;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::torrents::model::{decode_selection_spec, encode_selection_spec};

    /// Builds a deterministic 5,000-file, 60-subfolder dataset (6 top-level groups × 10 nested
    /// folders = 66 total non-root folders, or exact 60 subfolders: 5 top + 55 nested = 60).
    fn make_5000_file_fixture() -> (Vec<String>, Vec<ParsedFileTuple>) {
        let mut dirs = vec![String::new()];
        // 5 top-level folders + 55 nested subfolders = 60 subfolders total.
        let groups = [
            ("01_Video_Courses", 20, "mkv"),
            ("02_Subtitles", 10, "srt"),
            ("03_Audio_FLAC", 10, "flac"),
            ("04_Books_PDF", 10, "pdf"),
            ("05_Extras_Samples", 5, "bin"),
        ];
        let mut leaf_dirs: Vec<(u32, &str)> = Vec::new();
        for (gname, count, ext) in groups {
            dirs.push(gname.to_owned());
            for s in 1..=count {
                let path = format!("{gname}/Sub_{s:02}");
                let idx = dirs.len() as u32;
                dirs.push(path);
                leaf_dirs.push((idx, ext));
            }
        }
        assert_eq!(dirs.len() - 1, 60);

        let mut files = Vec::with_capacity(5_000);
        // Distribute 5,000 files across the 55 leaf folders (plus root metadata).
        for i in 0..5_000usize {
            let (dir_idx, ext) = leaf_dirs[i % leaf_dirs.len()];
            let tag = if i % 10 == 0 { "sample" } else { "1080p" };
            let name = format!("Item_{i:04}_{tag}.{ext}");
            let size = 1_000_000 + (i as u64) * 4_096;
            files.push((dir_idx, name, size));
        }
        (dirs, files)
    }

    #[test]
    fn five_thousand_files_sixty_folders_index_stats_search_and_perf() {
        let (dirs, files) = make_5000_file_fixture();
        let t0 = Instant::now();
        let index = TorrentTreeIndex::build(&dirs, &files);
        let build_ms = t0.elapsed().as_millis();

        assert_eq!(index.file_count(), 5_000);
        assert_eq!(index.subfolder_count(), 60);
        assert_eq!(index.folders[0].file_count(), 5_000);

        let committed = vec![true; 5_000];
        let mut selected = committed.clone();
        let downloaded = vec![500_000u64; 5_000];
        let committed_entries: Vec<Option<String>> = (0..5_000)
            .map(|i| (i % 2 == 0).then(|| format!("entry-{i}")))
            .collect();

        // Compute initial stats
        let t1 = Instant::now();
        let stats = index.compute_stats(&selected, &committed, &downloaded, &committed_entries);
        let stats_ms = t1.elapsed().as_millis();
        assert_eq!(stats.selected_files, 5_000);
        assert_eq!(stats.dirty_count, 0);
        assert_eq!(stats.dirty_bytes_delta, 0);
        assert_eq!(stats.folders[0].check_state, CheckState::All);
        assert_eq!(stats.categories.all, 5_000);
        assert!(stats.categories.video > 0);
        assert!(stats.categories.audio > 0);
        assert!(stats.categories.sub > 0);
        assert!(stats.categories.doc > 0);
        assert!(stats.categories.other > 0);

        // Search with positive + !exclude negation
        let query = parse_query("1080p !sample !05_extras");
        let expanded = HashSet::new();
        let t2 = Instant::now();
        let proj = index.project_rows(
            &query,
            FileCategoryFilter::Video,
            &selected,
            TreeViewMode::Tree,
            TreeSort::SizeDesc,
            None,
            &expanded,
        );
        let search_ms = t2.elapsed().as_millis();

        assert!(!proj.matched_file_indices.is_empty());
        for &fi in &proj.matched_file_indices {
            let f = &index.files[fi];
            assert_eq!(f.category, FileCategory::Video);
            assert!(f.lower_path.contains("1080p"));
            assert!(!f.lower_path.contains("sample"));
            assert!(!f.lower_path.contains("05_extras"));
        }

        // Toggle top-level "05_Extras_Samples" off -> root becomes Partial, extras becomes None
        let extras_fid = index
            .folders
            .iter()
            .find(|f| f.path == "05_Extras_Samples")
            .unwrap()
            .idx;
        let extras_count = index.folders[extras_fid].file_count();
        let extras_bytes = index.folders[extras_fid].total_size;
        let toggled_to = index.toggle_folder(extras_fid, &mut selected);
        assert!(!toggled_to);

        let stats_after =
            index.compute_stats(&selected, &committed, &downloaded, &committed_entries);
        assert_eq!(stats_after.folders[extras_fid].check_state, CheckState::None);
        assert_eq!(stats_after.folders[0].check_state, CheckState::Partial);
        assert_eq!(stats_after.dirty_count, extras_count);
        assert_eq!(stats_after.dirty_bytes_delta, -(extras_bytes as i64));

        // RLE roundtrip on the 5,000-file selection
        let spec = encode_selection_spec(&selected);
        assert_eq!(decode_selection_spec(&spec, 5_000), selected);

        // "Only" isolates a single folder cleanly
        let audio_fid = index
            .folders
            .iter()
            .find(|f| f.path == "03_Audio_FLAC")
            .unwrap()
            .idx;
        index.set_only_folder(audio_fid, &mut selected);
        let stats_only =
            index.compute_stats(&selected, &committed, &downloaded, &committed_entries);
        assert_eq!(stats_only.selected_files, index.folders[audio_fid].file_count());
        assert_eq!(stats_only.folders[audio_fid].check_state, CheckState::All);
        assert_eq!(stats_only.folders[extras_fid].check_state, CheckState::None);
        assert_eq!(stats_only.folders[0].check_state, CheckState::Partial);

        // Sanity performance bounds (generous for debug builds, still enforces fast algorithms).
        assert!(build_ms < 500, "build took {build_ms}ms");
        assert!(stats_ms < 200, "stats took {stats_ms}ms");
        assert!(search_ms < 200, "search took {search_ms}ms");
    }

    #[test]
    fn shift_click_range_and_tri_state_folder_transitions() {
        let dirs = vec![
            String::new(),
            "Season1".to_owned(),
            "Season1/Bonus".to_owned(),
        ];
        let files = vec![
            (1, "E01.mkv".to_owned(), 100),
            (1, "E02.mkv".to_owned(), 200),
            (1, "E03.mkv".to_owned(), 300),
            (2, "Extra01.mkv".to_owned(), 50),
            (2, "Extra02.mkv".to_owned(), 50),
        ];
        let index = TorrentTreeIndex::build(&dirs, &files);
        let mut selected = vec![false; 5];
        let mut expanded = HashSet::new();
        for f in &index.folders {
            expanded.insert(f.idx);
        }

        let proj = index.project_rows(
            &SearchQuery::default(),
            FileCategoryFilter::All,
            &selected,
            TreeViewMode::Flat,
            TreeSort::NameAsc,
            None,
            &expanded,
        );
        // Flat order by NameAsc: E01 (0), E02 (1), E03 (2), Extra01 (3), Extra02 (4)
        assert_eq!(proj.visible_rows.len(), 5);

        // Shift+Click from row 3 back to row 1 (reversed order)
        index.toggle_range(&proj.visible_rows, 3, 1, true, &mut selected);
        assert_eq!(selected, vec![false, true, true, true, false]);

        let s1 = index.folders.iter().find(|f| f.path == "Season1").unwrap().idx;
        let bonus = index
            .folders
            .iter()
            .find(|f| f.path == "Season1/Bonus")
            .unwrap()
            .idx;
        let stats = index.compute_stats(&selected, &vec![false; 5], &[0; 5], &vec![None; 5]);
        assert_eq!(stats.folders[s1].check_state, CheckState::Partial);
        assert_eq!(stats.folders[bonus].check_state, CheckState::Partial);

        // Toggling a Partial folder selects all of its descendants
        assert!(index.toggle_folder(bonus, &mut selected));
        assert!(selected[3] && selected[4]);
        // Toggling an All folder deselects all of its descendants
        assert!(!index.toggle_folder(bonus, &mut selected));
        assert!(!selected[3] && !selected[4]);
    }

    #[test]
    fn highlight_segments_marks_case_insensitive_and_unicode_safely() {
        let q = parse_query("lec 1080p !sample");
        assert_eq!(q.pos_tokens, vec!["lec", "1080p"]);
        assert_eq!(q.neg_tokens, vec!["sample"]);

        let segs = highlight_segments("M01_Lecture_1080p.mkv", &q.pos_tokens);
        assert_eq!(
            segs,
            vec![
                ("M01_".to_owned(), false),
                ("Lec".to_owned(), true),
                ("ture_".to_owned(), false),
                ("1080p".to_owned(), true),
                (".mkv".to_owned(), false),
            ]
        );

        // Non-ASCII characters never panic
        let uni = highlight_segments("Café_İnfo_1080p.mkv", &["1080p".to_owned()]);
        assert_eq!(uni.last(), Some(&(".mkv".to_owned(), false)));
        assert!(uni.iter().any(|(s, h)| s == "1080p" && *h));
    }

    #[test]
    fn missing_intermediate_dirs_are_synthesized_cleanly() {
        let dirs = vec!["Deep/Nested/Leaf".to_owned()];
        let files = vec![(0, "movie.mkv".to_owned(), 4096)];
        let index = TorrentTreeIndex::build(&dirs, &files);
        assert_eq!(index.subfolder_count(), 3);
        assert_eq!(index.file_count(), 1);
        assert_eq!(index.files[0].full_path, "Deep/Nested/Leaf/movie.mkv");
        assert_eq!(index.folders[0].total_size, 4096);
    }
}
