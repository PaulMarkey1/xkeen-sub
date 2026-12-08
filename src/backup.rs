use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::process::Command;

use crate::terminal::{error, info, info_prefix, menu_item, menu_item_prefix, read_input, success, title, warning, ProgressBar};

type AppResult<T> = Result<T, Box<dyn Error>>;

pub(crate) const BACKUP_DIR: &str = "/opt/etc/xkeen-sub/backup";
const XRAY_BACKUP_DIR: &str = "/opt/etc/xray/configs/backups";
const SUBSCRIPTIONS_FILE: &str = "/opt/etc/xkeen-sub/sub.json";
const BASELINE_DIR: &str = "/opt/etc/xkeen-sub/baseline";
const USER_ARCHIVE_FILE: &str = "/opt/etc/xkeen-sub/old-user-outbound.json";
const BLACKLIST_FILE: &str = "/opt/etc/xkeen-sub/blacklist.json";
const AUTO_UPDATE_FILE: &str = "/opt/etc/xkeen-sub/auto-update.json";
const SETTINGS_FILE: &str = "/opt/etc/xkeen-sub/backup-settings.json";
const AUTOMATIC_RETENTION_DAYS: i64 = 3;
const MIN_DAILY_LIMIT: usize = 5;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct BackupSettings {
    pub(crate) daily_limit: usize,
    pub(crate) mode: RetentionMode,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            daily_limit: 10,
            mode: RetentionMode::Automatic,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RetentionMode {
    Automatic,
    Unlimited,
}

impl Default for RetentionMode {
    fn default() -> Self {
        Self::Automatic
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BackupSource {
    pub(crate) path: PathBuf,
    pub(crate) category: String,
}

#[derive(Clone, Debug)]
struct BackupRecord {
    id: String,
    path: PathBuf,
    date: String,
    number: usize,
    is_full: bool,
}

pub(crate) struct BackupSession {
    id: String,
    path: PathBuf,
    log_path: PathBuf,
    finished: bool,
    snapshot_complete: bool,
    snapshot_mappings: HashMap<PathBuf, PathBuf>,
    snapshot_metadata: HashMap<PathBuf, FileMetadata>,
    planned_files: usize,
    saved_files: usize,
    outcome_status: String,
    outcome_summary: String,
    allow_prune: bool,
    subscriptions: Vec<String>,
    updated_subscriptions: Vec<String>,
    ephemeral: bool,
}

impl BackupSession {
    /// Creates an isolated journal for dry-run operations. It never creates a
    /// backup record and never captures or changes live configuration files.
    pub(crate) fn start_ephemeral(reason: &str) -> AppResult<Self> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "xkeen-sub-test-journal-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        let id = format!("test-{}-{nonce}", std::process::id());
        let mut session = Self::start_in_directory(reason, id, path)?;
        session.ephemeral = true;
        Ok(session)
    }

    pub(crate) fn start(reason: &str) -> AppResult<Self> {
        let session = Self::start_with_suffix(reason, "")?;
        Self::complete_startup_snapshot(session)
    }

    pub(crate) fn start_auto_update(reason: &str) -> AppResult<Self> {
        let session = Self::start_with_suffix(reason, "--auto-update")?;
        Self::complete_startup_snapshot(session)
    }

    fn start_user_backup(reason: &str) -> AppResult<Self> {
        let root = Path::new(BACKUP_DIR);
        fs::create_dir_all(root)?;
        let date = current_date()?;
        let mut number = next_user_backup_number(root, &date)?;
        let (id, path) = loop {
            let suffix = if number == 0 { String::new() } else { number.to_string() };
            let id = format!("{date}--user-backup{suffix}");
            let path = root.join(&id);
            match fs::create_dir(&path) {
                Ok(()) => break (id, path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
                Err(e) => return Err(format!("Не удалось создать резервную запись {id}: {e}").into()),
            }
        };
        let session = Self::start_in_directory(reason, id, path)?;
        Self::complete_startup_snapshot(session)
    }

    fn complete_startup_snapshot(mut session: Self) -> AppResult<Self> {
        if let Err(error) = session.capture_full_snapshot() {
            let path = session.path.clone();
            let _ = fs::remove_dir_all(path);
            return Err(error);
        }
        Ok(session)
    }

    fn capture_full_snapshot(&mut self) -> AppResult<()> {
        let mut sources = Vec::new();
        collect_snapshot_files(&mut sources, true)?;
        sources.sort_by(|a, b| a.path.cmp(&b.path));
        if sources.is_empty() { return Err("Полный снимок не создан: не найдены файлы конфигурации.".into()); }
        self.planned_files = sources.len();
        let saved = self.backup_files_inner(&sources, None)?;
        if saved != sources.len() { return Err(format!("Полный снимок неполон: сохранено {saved} из {} файлов.", sources.len()).into()); }
        self.snapshot_mappings = read_file_mappings(&self.log_path)?.into_iter().collect();
        self.snapshot_metadata = read_file_metadata_map(&self.log_path)?;
        if self.snapshot_mappings.len() != saved || self.snapshot_metadata.len() != saved {
            return Err("Полный снимок неполон: не удалось загрузить индексы файлов и метаданных.".into());
        }
        self.snapshot_complete = true;
        self.event("SNAPSHOT", &format!("FULL_V2 files={saved}"))?;
        self.event("SNAPSHOT", "Полный снимок рабочих конфигураций Xray и данных подписок создан и проверен.")?;
        Ok(())
    }
    fn start_with_suffix(reason: &str, suffix: &str) -> AppResult<Self> {
        let root = Path::new(BACKUP_DIR);
        fs::create_dir_all(root)
            .map_err(|e| format!("Не удалось создать каталог резервных копий {}: {e}", root.display()))?;

        let date = current_date()?;
        let mut number = next_number(root, &date)?;
        let (id, path) = loop {
            let id = format!("{date}--backup{number}{suffix}");
            let path = root.join(&id);
            match fs::create_dir(&path) {
                Ok(()) => break (id, path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
                Err(e) => return Err(format!("Не удалось создать резервную запись {id}: {e}").into()),
            }
        };
        Self::start_in_directory(reason, id, path)
    }

    fn start_in_directory(reason: &str, id: String, path: PathBuf) -> AppResult<Self> {
        let date = current_date()?;
        let log_path = path.join("log.txt");
        let mut log = OpenOptions::new().write(true).create_new(true).open(&log_path)
            .map_err(|e| format!("Не удалось создать {}: {e}", log_path.display()))?;
        let now = current_time()?;
        let pid = std::process::id();
        let header = format!(
            "============================================================\n\
             XKEEN-SUB — ЖУРНАЛ ОБНОВЛЕНИЯ\n\
             ============================================================\n\
             ID резервной записи: {id}\n\
             Дата и время: {date} {now}\n\
             PID процесса: {pid}\n\
             Причина создания: {reason}\n\
             Подписки: определяются\n\
             Итоговый статус: ВЫПОЛНЯЕТСЯ\n\
             Планируется изменить файлов: 0\n\
             Сохранено файлов: 0\n\
             Результат: Обновление ещё выполняется.\n\
             ------------------------------------------------------------\n\
             ПОДРОБНЫЙ ЖУРНАЛ\n\
             ------------------------------------------------------------\n"
        );
        log.write_all(header.as_bytes())?;
        log.sync_all()?;

        let mut session = Self {
            id, path, log_path, finished: false, snapshot_complete: false,
            snapshot_mappings: HashMap::new(), snapshot_metadata: HashMap::new(),
            planned_files: 0, saved_files: 0,
            outcome_status: "ВЫПОЛНЯЕТСЯ".to_owned(),
            outcome_summary: "Обновление ещё выполняется.".to_owned(),
            allow_prune: false,
            subscriptions: Vec::new(),
            updated_subscriptions: Vec::new(),
            ephemeral: false,
        };
        session.event("UPDATE", "Создана резервная запись. Начато выполнение update.")?;
        session.event("UPDATE", &format!("Причина создания: {reason}"))?;
        Ok(session)
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn set_subscriptions(&mut self, subscriptions: Vec<String>) {
        self.subscriptions = subscriptions;
    }

    pub(crate) fn set_updated_subscriptions(&mut self, subscriptions: Vec<String>) {
        self.updated_subscriptions = subscriptions;
    }

    pub(crate) fn is_running(&self) -> bool {
        self.outcome_status == "ВЫПОЛНЯЕТСЯ"
    }

    pub(crate) fn event(&mut self, level: &str, message: &str) -> AppResult<()> {
        let line = match (current_date(), current_time()) {
            (Ok(date), Ok(time)) => format!("[{date} {time}] {level}: {message}\n"),
            _ => format!("[дата и время неизвестны] {level}: {message}\n"),
        };
        let mut file = OpenOptions::new().append(true).open(&self.log_path)
            .map_err(|e| format!("Не удалось открыть журнал {}: {e}", self.log_path.display()))?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        if self.id.ends_with("--auto-update") {
            let auto_log_message = if level == "SUMMARY" {
                message.to_owned()
            } else {
                format!("{level}: {message}")
            };
            if let Err(error) = crate::auto_update::log_event(&auto_log_message) {
                eprintln!("xkeen-sub auto-update: не удалось записать журнал: {error}");
            }
        }
        Ok(())
    }

    pub(crate) fn set_plan_count(&mut self, count: usize) {
        self.planned_files = count;
    }

    pub(crate) fn backup_files(&mut self, sources: &[BackupSource]) -> AppResult<usize> {
        self.backup_files_inner(sources, None)
    }

    pub(crate) fn backup_files_with_progress(&mut self, sources: &[BackupSource], progress: &mut ProgressBar) -> AppResult<usize> {
        self.backup_files_inner(sources, Some(progress))
    }

    fn backup_files_inner(&mut self, sources: &[BackupSource], mut progress: Option<&mut ProgressBar>) -> AppResult<usize> {
        if self.snapshot_complete {
            for source in sources {
                if !self.verify_original(&source.path)? {
                    return Err(format!("Файл не совпадает с исходным полным снимком; применение остановлено: {}", source.path.display()).into());
                }
                if let Some(progress) = progress.as_deref_mut() { progress.advance("Проверка полного снимка"); }
            }
            self.event("BACKUP", &format!("Проверено по полному снимку файлов: {}.", sources.len()))?;
            return Ok(sources.len());
        }
        if sources.is_empty() {
            self.event("BACKUP", "Нет существующих файлов, требующих резервного копирования.")?;
            return Ok(0);
        }

        let mut basename_counts: HashMap<String, usize> = HashMap::new();
        for source in sources {
            let name = source.path.file_name().and_then(|v| v.to_str())
                .ok_or_else(|| format!("Не удалось определить имя файла {}", source.path.display()))?;
            *basename_counts.entry(name.to_owned()).or_default() += 1;
        }

        let mut saved = 0usize;
        for source in sources {
            let source_metadata = fs::symlink_metadata(&source.path)
                .map_err(|e| format!("Не удалось проверить исходный путь {}: {e}", source.path.display()))?;
            if source_metadata.file_type().is_symlink() {
                return Err(format!("Резервирование символических ссылок не поддерживается: {}", source.path.display()).into());
            }
            let original = source.path.canonicalize()
                .map_err(|e| format!("Не удалось определить исходный путь {}: {e}", source.path.display()))?;
            if !original.is_file() {
                return Err(format!("Резервируемый объект не является обычным файлом: {}", original.display()).into());
            }
            let name = original.file_name().and_then(|v| v.to_str())
                .ok_or_else(|| format!("Недопустимое имя файла: {}", original.display()))?;
            let duplicate = basename_counts.get(name).copied().unwrap_or(0) > 1 || name == "log.txt" || name == ".log.txt.tmp";
            let stored_relative = if duplicate {
                original.strip_prefix("/").map_err(|_| "Исходный путь должен быть абсолютным.")?.to_path_buf()
            } else {
                PathBuf::from(name)
            };
            validate_relative_path(&stored_relative)?;
            let destination = self.path.join(&stored_relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }

            let original_bytes = fs::read(&original)
                .map_err(|e| format!("Не удалось прочитать {}: {e}", original.display()))?;
            fs::copy(&original, &destination)
                .map_err(|e| format!("Не удалось скопировать {}: {e}", original.display()))?;
            let copied_bytes = fs::read(&destination)
                .map_err(|e| format!("Не удалось проверить копию {}: {e}", destination.display()))?;
            if original_bytes != copied_bytes {
                let _ = fs::remove_file(&destination);
                return Err(format!("Побайтовая проверка резервной копии не пройдена: {}", original.display()).into());
            }

            let stored = stored_relative.to_string_lossy();
            self.event(
                "BACKUP",
                &format!("Сохранён файл: {} -> {} ({} байт; категория: {}).", original.display(), stored, original_bytes.len(), source.category),
            )?;
            self.append_file_mapping(&original, &stored_relative)?;
            self.append_file_metadata(&original, source_metadata.mode() & 0o7777, source_metadata.uid(), source_metadata.gid(), &original_bytes)?;
            saved += 1;
            self.saved_files = saved;
            if let Some(progress) = progress.as_deref_mut() {
                progress.advance("Создание резервной копии");
            }
        }

        self.saved_files = saved;
        self.event("BACKUP", &format!("Побайтовая проверка успешно пройдена для {saved} файлов."))?;
        Ok(saved)
    }

    pub(crate) fn verify_original(&self, source: &Path) -> AppResult<bool> {
        let target = canonical_target_path(source)?;
        let stored = if self.snapshot_complete {
            self.snapshot_mappings.get(&target).cloned()
        } else {
            read_file_mappings(&self.log_path)?.into_iter()
                .find(|(original, _)| original == &target).map(|(_, stored)| stored)
        };
        let Some(stored) = stored else { return Ok(false); };
        let backup_file = self.path.join(stored);
        match fs::symlink_metadata(&backup_file) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {}
            _ => return Ok(false),
        }
        let expected = match fs::read(backup_file) {
            Ok(bytes) => bytes,
            Err(_) => return Ok(false),
        };
        let source_metadata = match fs::symlink_metadata(&target) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => metadata,
            _ => return Ok(false),
        };
        let actual = match fs::read(&target) {
            Ok(bytes) => bytes,
            Err(_) => return Ok(false),
        };
        if actual != expected { return Ok(false); }
        let expected_metadata = if self.snapshot_complete {
            self.snapshot_metadata.get(&target).copied()
        } else {
            read_file_metadata(&self.log_path, &target)?
        };
        let Some(expected_metadata) = expected_metadata else { return Ok(false); };
        if file_checksum(&expected) != expected_metadata.checksum { return Ok(false); }
        Ok(source_metadata.mode() & 0o7777 == expected_metadata.mode
            && source_metadata.uid() == expected_metadata.uid
            && source_metadata.gid() == expected_metadata.gid)
    }

    /// Removes this snapshot only when every tracked file is still byte- and
    /// metadata-identical and the set of tracked files has not changed.
    pub(crate) fn discard_if_unchanged(&mut self) -> AppResult<bool> {
        if !self.snapshot_complete {
            return Ok(false);
        }

        let mut current_sources = Vec::new();
        collect_snapshot_files(&mut current_sources, true)?;
        let current_paths: HashSet<PathBuf> = current_sources.iter()
            .map(|source| canonical_target_path(&source.path))
            .collect::<AppResult<HashSet<_>>>()?;
        let snapshot_paths: HashSet<PathBuf> = self.snapshot_mappings.keys().cloned().collect();

        if current_paths != snapshot_paths {
            return Ok(false);
        }
        for source in &current_sources {
            if !self.verify_original(&source.path)? {
                return Ok(false);
            }
        }

        fs::remove_dir_all(&self.path)?;
        Ok(true)
    }

    pub(crate) fn outcome_status(&self) -> &str {
        &self.outcome_status
    }

    pub(crate) fn outcome_summary(&self) -> &str {
        &self.outcome_summary
    }

    pub(crate) fn restore_original(&mut self, source: &Path) -> AppResult<()> {
        let target = canonical_target_path(source)?;
        let stored = if self.snapshot_complete {
            self.snapshot_mappings.get(&target).cloned()
        } else {
            read_file_mappings(&self.log_path)?.into_iter()
                .find(|(original, _)| original == &target).map(|(_, stored)| stored)
        }.ok_or_else(|| format!("В резервной копии нет исходного файла: {}", target.display()))?;
        let backup_file = self.path.join(&stored);
        let backup_metadata = fs::symlink_metadata(&backup_file)
            .map_err(|error| format!("Не удалось проверить резервный файл {}: {error}", backup_file.display()))?;
        if backup_metadata.file_type().is_symlink() || !backup_metadata.is_file() {
            return Err(format!("Резервный объект не является обычным файлом: {}", backup_file.display()).into());
        }
        let backup_bytes = fs::read(&backup_file)
            .map_err(|error| format!("Не удалось прочитать резервный файл {}: {error}", backup_file.display()))?;
        let metadata = if self.snapshot_complete {
            self.snapshot_metadata.get(&target).copied()
        } else {
            read_file_metadata(&self.log_path, &target)?
        }.ok_or_else(|| format!("В журнале отсутствуют метаданные исходного файла: {}", target.display()))?;
        if file_checksum(&backup_bytes) != metadata.checksum {
            return Err(format!("Контрольная сумма резервного файла не совпадает: {}", backup_file.display()).into());
        }
        restore_file_atomically(&target, &backup_bytes, metadata)?;
        self.event("ROLLBACK", &format!("Исходный файл восстановлен и проверен: {}", target.display())).ok();
        Ok(())
    }

    fn append_file_metadata(&mut self, original: &Path, mode: u32, uid: u32, gid: u32, bytes: &[u8]) -> AppResult<()> {
        let path = serde_json::to_string(&original.display().to_string())?;
        let checksum = file_checksum(bytes);
        let line = format!("Метаданные: {path} -> {mode:o} {uid} {gid} {checksum:016x}\n");
        let mut file = OpenOptions::new().append(true).open(&self.log_path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    }

    fn append_file_mapping(&mut self, original: &Path, stored: &Path) -> AppResult<()> {
        // This human-readable mapping is also the restore index; no separate metadata file is stored.
        let original_value = serde_json::to_string(&original.display().to_string())?;
        let stored_value = serde_json::to_string(&stored.to_string_lossy().to_string())?;
        let line = format!("Файл: {original_value} -> {stored_value}\n");
        let mut file = OpenOptions::new().append(true).open(&self.log_path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    }

    pub(crate) fn set_outcome(&mut self, status: &str, summary: &str, allow_prune: bool) {
        self.outcome_status = status.to_owned();
        self.outcome_summary = summary.to_owned();
        self.allow_prune = allow_prune;
    }

    pub(crate) fn finish(&mut self) -> AppResult<()> {
        if self.finished {
            return Ok(());
        }
        self.event("UPDATE", &self.outcome_summary.clone())?;
        let existing = fs::read_to_string(&self.log_path)?;
        let marker = "ПОДРОБНЫЙ ЖУРНАЛ\n";
        let detail_start = existing.find(marker)
            .ok_or("В журнале отсутствует раздел подробной хронологии.")?;
        let details = &existing[detail_start..];
        let now = current_time()?;
        let header = format!(
            "============================================================\n\
             XKEEN-SUB — ЖУРНАЛ ОБНОВЛЕНИЯ\n\
             ============================================================\n\
             ID резервной записи: {}\n\
             Дата и время завершения: {} {}\n\
             PID процесса: {}\n\
             Обрабатываемые подписки: {}\n\
             Подписки с изменениями: {}\n\
             Итоговый статус: {}\n\
             Планируется изменить файлов: {}\n\
             Сохранено файлов: {}\n\
             Результат: {}\n\
             ------------------------------------------------------------\n",
            self.id, current_date()?, now, std::process::id(), if self.subscriptions.is_empty() { "—".to_owned() } else { self.subscriptions.join(", ") }, if self.updated_subscriptions.is_empty() { "—".to_owned() } else { self.updated_subscriptions.join(", ") }, self.outcome_status, self.planned_files, self.saved_files, self.outcome_summary
        );
        let temporary = self.path.join(".log.txt.tmp");
        {
            let mut file = File::create(&temporary)?;
            file.write_all(header.as_bytes())?;
            file.write_all(details.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&temporary, &self.log_path)?;
        self.finished = true;

        if self.allow_prune {
            match load_settings().and_then(|settings| prune_records(&settings, &self.id)) {
                Ok(removed) if removed > 0 => self.event("RETENTION", &format!("Автоматически удалено старых резервных записей: {removed}."))?,
                Ok(_) => {}
                Err(error) => self.event("RETENTION", &format!("Автоматическая очистка не выполнена; резервные записи сохранены: {error}"))?,
            }
        }
        Ok(())
    }
}

pub fn run() -> AppResult<()> {
    run_menu().map(|_| ())
}

pub fn run_command(args: &[String]) -> AppResult<()> {
    match args {
        [] => run_menu().map(|_| ()),
        [action] if action == "help" || action == "--help" => { print_help(); Ok(()) },
        [action] if action == "list" => list_interactive().map(|_| ()),
        [action, id] if action == "show" => show_record_cli(id),
        [action, id] if action == "log" => show_log_cli(id),
        [action, id] if action == "files" => show_files_cli(id),
        [action, id, confirm] if action == "restore" && confirm == "--yes" => restore_record_cli(id),
        [action, id, confirm] if action == "delete" && confirm == "--yes" => delete_record_cli(id),
        [action] if action == "user-backup" || action == "full" => create_full_backup(false),
        [action, confirm] if (action == "user-backup" || action == "full") && confirm == "--yes" => create_full_backup(true),
        [action] if action == "clear" => delete_all_backups(false),
        [action, confirm] if action == "clear" && confirm == "--yes" => delete_all_backups(true),
        [action, id] if action == "list" => show_record_cli(id),
        [action, value] if action == "limit" => {
            let limit = usize::try_from(parse_number(value, MIN_DAILY_LIMIT as u64, "дневной лимит")?)
                .map_err(|_| "Дневной лимит слишком велик.")?;
            let mut settings = load_settings()?;
            settings.daily_limit = limit;
            save_settings(&settings)?;
            success(&format!("Дневной лимит резервных копий — {limit} записей."));
            Ok(())
        }
        [action, value] if action == "mode" => {
            let mut settings = load_settings()?;
            settings.mode = parse_mode(value)?;
            save_settings(&settings)?;
            success(&format!("Режим хранения изменён: {}.", mode_label(&settings.mode)));
            Ok(())
        }
        _ => {
            print_help();
            Err("Неизвестная команда или неверные параметры backup. Используйте xkeen-sub backup --help.".into())
        }
    }
}

fn run_menu() -> AppResult<bool> {
    loop {
        let settings = load_settings()?;
        println!();
        title("XKEEN-SUB — НАСТРОЙКИ РЕЗЕРВИРОВАНИЯ");
        crate::terminal::separator("────────────────────────────────────────");
        info("Защита включена: перед изменением файлов сохраняется резервная копия.");
        info("Автоматическое хранение: 3 календарных дня. Минимум сохраняемых точек за день — 5.");
        menu_item("1", &format!("Лимит точек за день: {} (минимум 5)", settings.daily_limit));
        menu_item("2", &format!("Режим хранения: {}", mode_label(&settings.mode)));
        menu_item("3", "Просмотреть резервные копии");
        menu_item("4", "Создать user-backup");
        menu_item("5", "Удалить все точки восстановления");
        menu_item("6", "Назад");
        menu_item("0", "Выход");
        let choice = read_input("Выберите действие: ")?;
        match choice.as_str() {
            "1" => change_limit()?,
            "2" => change_mode()?,
            "3" => { if list_interactive()? { return Ok(true); } },
            "4" => create_full_backup(false)?,
            "5" => delete_all_backups(false)?,
            "6" => return Ok(false),
            "0" => return Ok(true),
            _ => error("Выберите пункт от 1 до 6 или 0 для выхода."),
        }
    }
}

fn change_limit() -> AppResult<()> {
    let current = load_settings()?.daily_limit;
    title("ЛИМИТ ЗАПИСЕЙ ЗА ДЕНЬ");
    info(&format!("Текущее значение: {current}"));
    info(&format!("Минимальное значение: {MIN_DAILY_LIMIT}"));
    loop {
        let value = read_input("Введите максимальное количество записей за день (0 — отмена): ")?;
        if value == "0" { return Ok(()); }
        match value.parse::<usize>() {
            Ok(limit) if limit >= MIN_DAILY_LIMIT => {
                let mut settings = load_settings()?;
                settings.daily_limit = limit;
                save_settings(&settings)?;
                success(&format!("Готово! Дневной лимит установлен: {limit}; сохраняется минимум {MIN_DAILY_LIMIT} точек."));
                return Ok(());
            }
            _ => error(&format!("Введите целое число не меньше {MIN_DAILY_LIMIT} или 0 для отмены.")),
        }
    }
}

fn change_mode() -> AppResult<()> {
    let settings = load_settings()?;
    title("РЕЖИМ ХРАНЕНИЯ");
    info(&format!("Текущий режим: {}", mode_label(&settings.mode)));
    menu_item("1", "Автоматический");
    menu_item("2", "Бессрочный");
    loop {
        match read_input("Выберите режим (0 — отмена): ")?.as_str() {
            "1" => {
                let mut settings = load_settings()?;
                settings.mode = RetentionMode::Automatic;
                save_settings(&settings)?;
                success("Автоматическая очистка включена: старые копии будут удаляться по заданным правилам.");
                return Ok(());
            }
            "2" => {
                let mut settings = load_settings()?;
                settings.mode = RetentionMode::Unlimited;
                save_settings(&settings)?;
                success("Резервные копии будут храниться, пока вы не удалите их вручную.");
                return Ok(());
            }
            "0" => return Ok(()),
            _ => error("Введите 1, 2 или 0."),
        }
    }
}

fn create_full_backup(confirmed: bool) -> AppResult<()> {
    title("СОЗДАНИЕ USER-BACKUP");
    info("Будет сохранён снимок рабочих конфигураций Xray, подписок, baseline и пользовательских подключений.");
    info("Служебные файлы программы, настройки хранения и каталоги резервных копий в снимок не входят.");
    if !confirmed && !confirm("Создать полную резервную копию текущего состояния?")? {
        warning("Создание user-backup отменено.");
        return Ok(());
    }
    let _lock = crate::update_lock::FileLock::acquire("/opt/var/run/xkeen-sub-update.lock")?
        .ok_or("Сейчас выполняется обновление или другая операция. Повторите создание резервной копии позже.")?;

    let mut backup = BackupSession::start_user_backup("Ручная точка восстановления user-backup")?;
    let saved = backup.saved_files;
    backup.set_outcome("ПОЛНЫЙ БЭКАП СОЗДАН", &format!("Полный снимок создан и проверен: {saved} файлов рабочих конфигураций Xray и данных подписок."), true);
    backup.finish()?;
    success(&format!("user-backup создан. Сохранено и проверено файлов: {saved}. ID: {}", backup.id()));
    Ok(())
}

fn collect_existing_backup_files(root: &Path, category: &str, output: &mut Vec<BackupSource>) -> AppResult<()> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Не удалось проверить каталог {}: {error}", root.display()).into()),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(format!("Каталог конфигурации не является обычным каталогом: {}", root.display()).into())
        }
        Ok(_) => collect_backup_files(root, category, output),
    }
}

fn collect_backup_files(root: &Path, category: &str, output: &mut Vec<BackupSource>) -> AppResult<()> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("Каталог конфигурации не найден: {}", root.display()).into());
        }
        Err(error) => return Err(format!("Не удалось проверить каталог {}: {error}", root.display()).into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("Каталог конфигурации не является обычным каталогом: {}", root.display()).into());
    }

    let mut entries = fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Не удалось проверить {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("Полный бэкап прерван: обнаружена символическая ссылка {}.", path.display()).into());
        }
        if metadata.is_dir() {
            if path == Path::new(BACKUP_DIR) || path == Path::new(XRAY_BACKUP_DIR) {
                continue;
            }
            collect_backup_files(&path, category, output)?;
        } else if metadata.is_file() {
            output.push(BackupSource { path, category: category.to_owned() });
        } else {
            return Err(format!("Полный бэкап прерван: неподдерживаемый объект {}.", path.display()).into());
        }
    }
    Ok(())
}

/// Collect only the restorable Xray and subscription configuration files.
fn collect_snapshot_files(output: &mut Vec<BackupSource>, require_xray_root: bool) -> AppResult<()> {
    validate_optional_directory(Path::new("/opt/etc/xkeen-sub"))?;
    let xray_root = Path::new("/opt/etc/xray/configs");
    if require_xray_root {
        collect_backup_files(xray_root, "Конфигурация Xray", output)?;
    } else {
        collect_existing_backup_files(xray_root, "Конфигурация Xray", output)?;
    }
    collect_optional_backup_file(Path::new(SUBSCRIPTIONS_FILE), "Реестр подписок", output)?;
    collect_optional_backup_file(Path::new(USER_ARCHIVE_FILE), "Архив пользовательских подключений", output)?;
    collect_optional_backup_file(Path::new(BLACKLIST_FILE), "Чёрный список подключений", output)?;
    collect_optional_backup_file(Path::new(AUTO_UPDATE_FILE), "Расписания автообновления", output)?;
    collect_existing_backup_files(Path::new(BASELINE_DIR), "Baseline подписок", output)?;
    Ok(())
}

fn validate_optional_directory(path: &Path) -> AppResult<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Не удалось проверить каталог {}: {error}", path.display()).into()),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(format!("Каталог конфигурации не является обычным каталогом: {}", path.display()).into())
        }
        Ok(_) => Ok(()),
    }
}

fn collect_optional_backup_file(path: &Path, category: &str, output: &mut Vec<BackupSource>) -> AppResult<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Не удалось проверить файл {}: {error}", path.display()).into()),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(format!("Путь конфигурации не является обычным файлом: {}", path.display()).into())
        }
        Ok(_) => {
            output.push(BackupSource { path: path.to_path_buf(), category: category.to_owned() });
            Ok(())
        }
    }
}

fn list_interactive() -> AppResult<bool> {
    loop {
        let records = load_records()?;
        title("XKEEN-SUB — РЕЗЕРВНЫЕ КОПИИ");
        if records.is_empty() {
            info("Резервных копий пока нет. Они появятся после первого обновления.");
            return Ok(false);
        }

        let settings = load_settings()?;
        println!();
        let mut previous_date = String::new();
        for (index, record) in records.iter().enumerate() {
            if record.date != previous_date {
                println!();
                crate::terminal::separator(&record.date);
                previous_date = record.date.clone();
            }
            let summary = read_summary(&record.path.join("log.txt"));
            let time = summary.get("time").cloned().unwrap_or_else(|| "неизвестно".to_owned());
            let status = summary.get("status").cloned().unwrap_or_else(|| "неизвестно".to_owned());
            let saved = summary.get("saved").cloned().unwrap_or_else(|| "?".to_owned());
            menu_item_prefix(&(index + 1).to_string(), &record_label(record), &format!("{time} · {status} · файлов сохранено: {saved}"));
        }
        println!();
        info(&format!("Всего резервных копий: {}", records.len()));
        info(&format!("Период хранения: {}", if settings.mode == RetentionMode::Unlimited {
            "бессрочно (автоматическое удаление отключено)".to_owned()
        } else { "3 календарных дня".to_owned() }));
        info(&format!("Дневной лимит: {}; минимум сохраняемых точек: {}", settings.daily_limit, MIN_DAILY_LIMIT));

        let input = read_input("Введите номер записи или 0 — назад: ")?;
        if input == "0" {
            return Ok(false);
        }
        match input.parse::<usize>() {
            Ok(number) if (1..=records.len()).contains(&number) => {
                let id = records[number - 1].id.clone();
                if show_record_menu(&id)? { return Ok(true); }
            }
            _ => error(&format!("Введите номер от 1 до {} или 0.", records.len())),
        }
    }
}

fn show_record_menu(id: &str) -> AppResult<bool> {
    let record = find_record(id)?;
    loop {
        let summary = read_summary(&record.path.join("log.txt"));
        println!();
        title("XKEEN-SUB — РЕЗЕРВНАЯ КОПИЯ");
        crate::terminal::separator("────────────────────────────────────────");
        info(&format!("ID: {}", record.id));
        info(&format!("Дата: {}", record.date));
        info(&format!("Время: {}", summary.get("time").map(String::as_str).unwrap_or("неизвестно")));
        info(&format!("Результат обновления: {}", summary.get("status").map(String::as_str).unwrap_or("неизвестно")));
        info(&format!("Сохранено файлов: {}", summary.get("saved").map(String::as_str).unwrap_or("?")));
        menu_item("1", "Просмотреть подробный журнал");
        menu_item("2", "Просмотреть список файлов");
        menu_item("3", "Восстановить резервную копию");
        menu_item("4", "Удалить резервную копию");
        menu_item("5", "Назад");
        menu_item("0", "Выход");
        match read_input("Выберите действие: ")?.as_str() {
            "1" => { if show_log(&record.path.join("log.txt"))? { return Ok(true); } },
            "2" => { if show_files(&record)? { return Ok(true); } },
            "3" => restore_record(&record, false)?,
            "4" => {
                if is_active_record(&record) {
                    warning("Нельзя удалить резервную запись, пока она используется работающим update.");
                    continue;
                }
                let all_records = load_records()?;
                if is_retention_protected(&record, &all_records)? {
                    warning("Эта точка защищена: первую точку дня и user-backup нельзя удалять вручную в течение трёх дней. Для принудительного удаления используйте функцию удаления всех точек.");
                    continue;
                }
                if confirm(&format!("Удалить резервную запись {}? Это действие нельзя отменить.", record.id))? {
                    fs::remove_dir_all(&record.path)?;
                    success("Резервная копия удалена.");
                    return Ok(false);
                }
            }
            "5" => return Ok(false),
            "0" => return Ok(true),
            _ => error("Выберите пункт от 1 до 5 или 0 для выхода."),
        }
    }
}

fn show_log(path: &Path) -> AppResult<bool> {
    title("ПОДРОБНЫЙ ЖУРНАЛ");
    let content = fs::read_to_string(path)?;
    println!("{content}");
    Ok(read_input("Enter — назад, 0 — выход: ")?.trim() == "0")
}

fn show_files(record: &BackupRecord) -> AppResult<bool> {
    title("ФАЙЛЫ В РЕЗЕРВНОЙ КОПИИ");
    let log_path = record.path.join("log.txt");
    let files = read_file_mappings(&log_path)?;
    let created = read_created_paths(&log_path)?;
    if files.is_empty() && created.is_empty() {
        info("В этой резервной записи нет файловых операций.");
    } else {
        for (source, stored) in files {
            info_prefix(&source.display().to_string(), &format!("сохранён в копии как {}.", stored.display()));
        }
        for path in created {
            info_prefix(&path.display().to_string(), "будет удалён при восстановлении — файл создан обновлением.");
        }
    }
    Ok(read_input("Enter — назад, 0 — выход: ")?.trim() == "0")
}

fn restore_record(record: &BackupRecord, confirmed: bool) -> AppResult<()> {
    let _lock = crate::update_lock::FileLock::acquire("/opt/var/run/xkeen-sub-update.lock")?
        .ok_or("Сейчас выполняется обновление или другая операция. Повторите восстановление позже.")?;
    if !record.path.is_dir() {
        return Err(format!("Резервная запись {} больше не существует.", record.id).into());
    }
    let log = record.path.join("log.txt");
    if read_full_snapshot_file_count(&log).is_some() { restore_full_snapshot_record(record, confirmed) }
    else { restore_legacy_record(record, confirmed) }
}

fn read_full_snapshot_file_count(log_path: &Path) -> Option<usize> {
    read_full_snapshot_version(log_path).and_then(|_| {
        fs::read_to_string(log_path).ok()?.lines().find_map(|line| {
            let value = line.split_once("SNAPSHOT: FULL_V1 files=")
                .or_else(|| line.split_once("SNAPSHOT: FULL_V2 files="))?.1;
            value.trim().parse::<usize>().ok()
        })
    })
}

fn read_full_snapshot_version(log_path: &Path) -> Option<u8> {
    fs::read_to_string(log_path).ok()?.lines().find_map(|line| {
        if line.contains("SNAPSHOT: FULL_V2 files=") { Some(2) }
        else if line.contains("SNAPSHOT: FULL_V1 files=") { Some(1) }
        else { None }
    })
}

fn is_full_snapshot_path(path: &Path) -> bool {
    is_full_snapshot_path_for_version(path, 2)
}

fn is_full_snapshot_path_for_version(path: &Path, version: u8) -> bool {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) { return false; }
    let xray_root = Path::new("/opt/etc/xray/configs");
    let xray_backups = Path::new(XRAY_BACKUP_DIR);
    path.starts_with(xray_root) && !path.starts_with(xray_backups)
        || path == Path::new(SUBSCRIPTIONS_FILE)
        || path == Path::new(USER_ARCHIVE_FILE)
        || path == Path::new(BLACKLIST_FILE)
        || (version >= 2 && path == Path::new(AUTO_UPDATE_FILE))
        || path.starts_with(Path::new(BASELINE_DIR))
}

fn validate_full_snapshot(record: &BackupRecord) -> AppResult<Vec<(PathBuf, PathBuf)>> {
    let log = record.path.join("log.txt");
    let version = read_full_snapshot_version(&log)
        .ok_or("В записи отсутствует подтверждение полного снимка FULL_V1/FULL_V2.")?;
    let count = read_full_snapshot_file_count(&log)
        .ok_or("В записи отсутствует корректное количество файлов полного снимка.")?;
    let mappings = read_file_mappings(&log)?;
    let metadata_map = read_file_metadata_map(&log)?;
    if mappings.len() != count || mappings.is_empty() || metadata_map.len() != count {
        return Err(format!("Полный снимок повреждён: указано {count} файлов, найдено {} сопоставлений и {} записей метаданных.", mappings.len(), metadata_map.len()).into());
    }
    let mut sources = BTreeSet::new();
    let mut stored_paths = BTreeSet::new();
    for (source, _) in &mappings {
        let mut parent = source.parent();
        while let Some(path) = parent {
            if sources.contains(path) {
                return Err(format!("Полный снимок содержит конфликт файла и каталога: {}", source.display()).into());
            }
            parent = path.parent();
        }
    }
    for (source, stored) in &mappings {
        if !is_full_snapshot_path_for_version(source, version) || !sources.insert(source.clone()) {
            return Err(format!("Недопустимый или повторяющийся путь снимка: {}", source.display()).into());
        }
        validate_relative_path(stored)?;
        if stored == Path::new("log.txt") || stored == Path::new(".log.txt.tmp") {
            return Err(format!("Резервный файл использует служебное имя журнала: {}", stored.display()).into());
        }
        if !stored_paths.insert(stored.clone()) {
            return Err(format!("Повторяется путь хранения: {}", stored.display()).into());
        }
        let saved = record.path.join(stored);
        let metadata = fs::symlink_metadata(&saved)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(format!("Резервный объект не является обычным файлом: {}", saved.display()).into());
        }
        let bytes = fs::read(&saved)?;
        let expected = metadata_map.get(source)
            .ok_or_else(|| format!("Нет метаданных: {}", source.display()))?;
        if file_checksum(&bytes) != expected.checksum {
            return Err(format!("Контрольная сумма не совпадает: {}", saved.display()).into());
        }
    }
    Ok(mappings)
}

fn apply_full_snapshot(record: &BackupRecord) -> AppResult<()> {
    let version = read_full_snapshot_version(&record.path.join("log.txt"))
        .ok_or("Не удалось определить версию полного снимка.")?;
    let mappings = validate_full_snapshot(record)?;
    let log = record.path.join("log.txt");
    let metadata_map = read_file_metadata_map(&log)?;
    let snapshot_paths: BTreeSet<PathBuf> = mappings.iter().map(|(path, _)| path.clone()).collect();

    let mut current = Vec::new();
    collect_snapshot_files(&mut current, false)?;
    // Keep lexical /opt paths: Entware may expose /opt as a symlink, while
    // collect_snapshot_files has already rejected symlinks below that root.
    let current_paths: BTreeSet<PathBuf> = current.iter()
        .map(|source| source.path.clone())
        .collect();

    for extra in current_paths.difference(&snapshot_paths) {
        if !is_full_snapshot_path_for_version(extra, version) {
            // Files introduced after an older snapshot format was created
            // were never captured by that snapshot and must be preserved.
            continue;
        }
        fs::remove_file(extra)
            .map_err(|error| format!("Не удалось удалить лишний файл {}: {error}", extra.display()))?;
    }
    // A path that was a file in the snapshot may now be a directory. Its
    // contents are outside the snapshot file set, so remove that directory
    // before atomically restoring the original file.
    for target in &snapshot_paths {
        match fs::symlink_metadata(target) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("Нельзя восстановить файл поверх символической ссылки: {}", target.display()).into());
            }
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(target)
                .map_err(|error| format!("Не удалось удалить каталог, занявший место файла {}: {error}", target.display()))?,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Не удалось проверить путь {}: {error}", target.display()).into()),
        }
    }

    for (source, stored) in &mappings {
        let bytes = fs::read(record.path.join(stored))?;
        let metadata = metadata_map.get(source)
            .ok_or_else(|| format!("Нет метаданных: {}", source.display()))?;
        restore_file_atomically(source, &bytes, *metadata)?;
    }

    let mut check = Vec::new();
    collect_snapshot_files(&mut check, false)?;
    let actual: BTreeSet<PathBuf> = check.iter()
        .map(|source| source.path.canonicalize().map_err(|error| format!("Не удалось проверить {}: {error}", source.path.display())))
        .collect::<Result<_, _>>()?;
    if actual != snapshot_paths {
        return Err("Набор файлов после восстановления не совпадает со снимком.".into());
    }

    for (source, stored) in &mappings {
        let expected = fs::read(record.path.join(stored))?;
        let actual = fs::read(source)?;
        let metadata = metadata_map.get(source)
            .ok_or_else(|| format!("Нет метаданных: {}", source.display()))?;
        let restored = fs::metadata(source)?;
        if actual != expected
            || restored.mode() & 0o7777 != metadata.mode
            || restored.uid() != metadata.uid
            || restored.gid() != metadata.gid
        {
            return Err(format!("Проверка восстановленного файла не пройдена: {}", source.display()).into());
        }
    }
    Ok(())
}

fn restore_full_snapshot_record(record: &BackupRecord, confirmed: bool) -> AppResult<()> {
    if is_active_record(record) {
        let message = "Нельзя восстанавливать резервную запись, пока она используется работающим update.";
        if confirmed { return Err(message.into()); }
        warning(message);
        return Ok(());
    }
    let status=read_summary(&record.path.join("log.txt")).get("status").cloned().unwrap_or_default();
    if status.is_empty() {
        let message = "В журнале полного снимка отсутствует итоговый статус. Восстановление запрещено.";
        if confirmed { return Err(message.into()); }
        warning(message);
        return Ok(());
    }
    validate_full_snapshot(record)?;
    if !confirmed && !confirm(&format!("Восстановить полный снимок {}? Все конфигурации Xray и xkeen-sub будут возвращены к состоянию точки; более поздние файлы будут удалены.",record.id))? {
        warning("Восстановление отменено."); return Ok(());
    }
    let mut safety=BackupSession::start("Полный защитный снимок перед восстановлением")?;
    safety.set_outcome("УСПЕШНО","Создан полный защитный снимок текущего состояния перед восстановлением.",false);
    safety.finish()?;
    let safety_record=find_record(safety.id())?;
    if let Err(error)=apply_full_snapshot(record) {
        let rollback=apply_full_snapshot(&safety_record);
        let restart=crate::update_apply::start_xkeen_after_restore_rollback(&mut safety);
        let msg=rollback.as_ref().map(|_|"успешно".to_owned()).unwrap_or_else(|e|format!("ошибка: {e}"));
        safety.event("RESTORE",&format!("Ошибка восстановления {}: {error}; откат: {msg}; запуск XKeen: {restart}",record.id))?;
        return Err(format!("Не удалось восстановить снимок: {error}; откат: {msg}").into());
    }
    if let Err(error)=crate::update_apply::restart_xkeen_after_restore(&mut safety) {
        let rollback=apply_full_snapshot(&safety_record);
        let restart=crate::update_apply::start_xkeen_after_restore_rollback(&mut safety);
        let msg=rollback.as_ref().map(|_|"успешно".to_owned()).unwrap_or_else(|e|format!("ошибка: {e}"));
        safety.event("RESTORE",&format!("Ошибка запуска XKeen: {error}; откат: {msg}; запуск после отката: {restart}"))?;
        return Err(format!("Не удалось запустить XKeen: {error}; откат: {msg}").into());
    }
    if let Err(error)=crate::current_connection::clear_after_restore() {
        let rollback=apply_full_snapshot(&safety_record);
        let restart=crate::update_apply::start_xkeen_after_restore_rollback(&mut safety);
        let msg=rollback.as_ref().map(|_|"успешно".to_owned()).unwrap_or_else(|e|format!("ошибка: {e}"));
        safety.event("RESTORE",&format!("Не удалось очистить ручной выбор/обновить cron: {error}; откат: {msg}; запуск после отката: {restart}"))?;
        return Err(format!("Не удалось завершить восстановление: {error}; откат: {msg}").into());
    }
    safety.event("RESTORE",&format!("Полный снимок {} восстановлен и проверен.",record.id))?;
    match load_settings().and_then(|settings|prune_records(&settings,safety.id())) {
        Ok(n) if n>0=>safety.event("RETENTION",&format!("После восстановления удалено старых записей: {n}."))?,
        Ok(_)=>{},
        Err(e)=>{safety.event("RETENTION",&format!("Не удалось выполнить очистку: {e}"))?;warning("Восстановление завершено, но очистка не выполнена.");}
    }
    success("Полный снимок восстановлен. Состав файлов, содержимое и метаданные проверены.");
    Ok(())
}

fn restore_legacy_record(record: &BackupRecord, confirmed: bool) -> AppResult<()> {
    if is_active_record(record) {
        let message = "Нельзя восстанавливать резервную запись, пока она используется работающим update.";
        if confirmed { return Err(message.into()); }
        warning(message);
        return Ok(());
    }
    let status = read_summary(&record.path.join("log.txt")).get("status").cloned().unwrap_or_default();
    if status != "РЕЗЕРВНАЯ КОПИЯ СОЗДАНА" && status != "ПОЛНЫЙ БЭКАП СОЗДАН" && status != "УСПЕШНО" {
        let message = "Эта старая запись не содержит подтверждённую резервную копию. Восстановление запрещено.";
        if confirmed { return Err(message.into()); }
        warning(message);
        return Ok(());
    }
    let log_path = record.path.join("log.txt");
    let mappings = read_file_mappings(&log_path)?;
    let created_paths = read_created_paths(&log_path)?;
    if mappings.is_empty() && created_paths.is_empty() {
        let message = "В старой резервной записи нет файловых операций для восстановления.";
        if confirmed { return Err(message.into()); }
        warning(message);
        return Ok(());
    }

    if !confirmed && !confirm(&format!(
        "Восстановить старую резервную запись {}? Будут возвращены {} сохранённых файлов и удалены {} файлов, созданных обновлением.",
        record.id, mappings.len(), created_paths.len()
    ))? {
        warning("Восстановление отменено.");
        return Ok(());
    }

    // The rollback point is a full snapshot, even when the selected legacy
    // record contains only a subset of the configuration files.
    let mut safety = BackupSession::start("Полный защитный снимок перед восстановлением старой точки")?;
    safety.set_outcome("УСПЕШНО", "Создан полный защитный снимок текущего состояния перед восстановлением старой точки.", false);
    safety.finish()?;
    let safety_record = find_record(safety.id())?;

    let restore_result: AppResult<()> = (|| {
        for (source, stored) in &mappings {
            validate_relative_path(stored)?;
            let saved = record.path.join(stored);
            let metadata_file = fs::symlink_metadata(&saved)
                .map_err(|e| format!("Не удалось проверить резервный файл {}: {e}", saved.display()))?;
            if metadata_file.file_type().is_symlink() || !metadata_file.is_file() {
                return Err(format!("Резервный объект не является обычным файлом: {}", saved.display()).into());
            }
            let bytes = fs::read(&saved)?;
            let metadata = read_file_metadata(&log_path, source)?
                .ok_or_else(|| format!("В журнале отсутствуют метаданные файла: {}", source.display()))?;
            if file_checksum(&bytes) != metadata.checksum {
                return Err(format!("Контрольная сумма резервного файла не совпадает: {}", saved.display()).into());
            }
            restore_file_atomically(source, &bytes, metadata)?;
        }

        for path in &created_paths {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("Не удалось удалить созданный обновлением файл {}: {error}", path.display()).into()),
            }
            if path.exists() {
                return Err(format!("Файл, созданный обновлением, остался на месте: {}", path.display()).into());
            }
        }
        crate::update_apply::restart_xkeen_after_restore(&mut safety)?;
        crate::current_connection::clear_after_restore()?;
        Ok(())
    })();

    if let Err(error) = restore_result {
        let rollback = apply_full_snapshot(&safety_record);
        let service_restart = crate::update_apply::start_xkeen_after_restore_rollback(&mut safety);
        let rollback_text = rollback.as_ref().map(|_| "успешно".to_owned()).unwrap_or_else(|failure| format!("ошибка: {failure}"));
        safety.event("RESTORE", &format!("Восстановление старой точки не удалось: {error}; откат полного состояния: {rollback_text}; запуск XKeen после отката: {service_restart}"))?;
        return Err(format!("Восстановление старой точки не удалось: {error}; откат полного состояния: {rollback_text}").into());
    }

    safety.event("RESTORE", &format!("Старая резервная запись {} восстановлена; текущая конфигурация проверена.", record.id))?;
    match load_settings().and_then(|settings| prune_records(&settings, safety.id())) {
        Ok(removed) if removed > 0 => safety.event("RETENTION", &format!("После восстановления удалено старых записей: {removed}."))?,
        Ok(_) => {}
        Err(error) => {
            safety.event("RETENTION", &format!("Не удалось выполнить очистку после восстановления: {error}"))?;
            warning("Восстановление завершено, но автоматическая очистка резервных копий не выполнена.");
        }
    }
    success("Старая резервная запись восстановлена.");
    Ok(())
}

fn delete_all_backups(confirmed: bool) -> AppResult<()> {
    let _lock = crate::update_lock::FileLock::acquire("/opt/var/run/xkeen-sub-update.lock")?
        .ok_or("Сейчас выполняется обновление или другая операция. Повторите удаление позже.")?;
    let records=load_records()?;
    if records.is_empty(){info("Точек восстановления для удаления нет.");return Ok(());}
    if records.iter().any(is_active_record) {
        let message = "Нельзя удалить все точки, пока выполняется операция, использующая резервную запись. Повторите после её завершения.";
        if confirmed { return Err(message.into()); }
        warning(message);
        return Ok(());
    }
    title("УДАЛЕНИЕ ВСЕХ ТОЧЕК ВОССТАНОВЛЕНИЯ");
    warning("Будут удалены все копии, включая user-backup, первые точки дня и защищённые записи.");
    if !confirmed && !confirm(&format!("Безвозвратно удалить все {} точек восстановления?",records.len()))?{warning("Удаление отменено. Резервные копии не затронуты.");return Ok(());}
    let mut removed=0usize;
    for record in records {fs::remove_dir_all(&record.path).map_err(|e|format!("Не удалось удалить {}: {e}",record.id))?;removed+=1;}
    success(&format!("Удалены все точки восстановления: {removed}."));Ok(())
}

fn confirm(question: &str) -> AppResult<bool> {
    title("ПОДТВЕРЖДЕНИЕ");
    info(question);
    menu_item("1", "Да");
    menu_item("2", "Нет");
    loop {
        match read_input("Выберите пункт: ")?.as_str() {
            "1" => return Ok(true),
            "2" => return Ok(false),
            _ => error("Введите 1 или 2."),
        }
    }
}

fn load_settings() -> AppResult<BackupSettings> {
    match fs::read_to_string(SETTINGS_FILE) {
        Ok(text) => {
            let settings: BackupSettings = serde_json::from_str(&text)
                .map_err(|e| format!("Файл настроек резервирования повреждён: {e}"))?;
            if settings.daily_limit < MIN_DAILY_LIMIT {
                return Err("Настройки резервирования содержат значение ниже допустимого минимума.".into());
            }
            Ok(settings)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BackupSettings::default()),
        Err(error) => Err(error.into()),
    }
}

fn save_settings(settings: &BackupSettings) -> AppResult<()> {
    let _lock = crate::update_lock::FileLock::acquire("/opt/var/run/xkeen-sub-update.lock")?
        .ok_or("Сейчас выполняется обновление или другая операция. Повторите изменение настроек резервирования позже.")?;
    fs::create_dir_all(Path::new(SETTINGS_FILE).parent().ok_or("Не удалось определить каталог настроек.")?)?;
    let content = serde_json::to_vec_pretty(settings)?;
    let temporary = format!("{SETTINGS_FILE}.tmp");
    fs::write(&temporary, content)?;
    fs::rename(temporary, SETTINGS_FILE)?;
    Ok(())
}

fn parse_number(value: &str, minimum: u64, label: &str) -> AppResult<u64> {
    let number = value.parse::<u64>().map_err(|_| format!("Некорректное значение {label}: требуется целое число."))?;
    if number < minimum {
        return Err(format!("Значение {label} не может быть меньше {minimum}.").into());
    }
    Ok(number)
}

fn parse_mode(value: &str) -> AppResult<RetentionMode> {
    match value {
        "auto" => Ok(RetentionMode::Automatic),
        "unlimited" => Ok(RetentionMode::Unlimited),
        _ => Err("Режим должен быть auto или unlimited.".into()),
    }
}

fn mode_label(mode: &RetentionMode) -> &'static str {
    match mode {
        RetentionMode::Automatic => "Автоматический",
        RetentionMode::Unlimited => "Бессрочный",
    }
}

fn print_help() {
    title("XKEEN-SUB — УПРАВЛЕНИЕ РЕЗЕРВНЫМИ КОПИЯМИ");
    command_help("backup", "Открыть меню резервирования");
    command_help("backup limit N", "Установить дневной лимит записей (минимум 5)");
    command_help("backup mode auto|unlimited", "Выбрать хранение 3 дня или бессрочное хранение");
    command_help("backup user-backup --yes", "Создать ручную полную точку без вопросов");
    command_help("backup clear --yes", "Удалить все точки после явного подтверждения");
    command_help("backup list", "Просмотреть резервные копии");
    command_help("backup show ID", "Показать сведения о записи");
    command_help("backup log ID", "Показать подробный журнал");
    command_help("backup files ID", "Показать список файлов");
    command_help("backup restore ID --yes", "Восстановить запись");
    command_help("backup delete ID --yes", "Удалить одну запись, если она не защищена");
}

fn command_help(command: &str, description: &str) {
    crate::terminal::command_item(command, description);
}

fn load_records() -> AppResult<Vec<BackupRecord>> {
    let root = Path::new(BACKUP_DIR);
    if !root.exists() { return Ok(Vec::new()); }
    let mut records = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() { continue; }
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((date, number, is_full)) = parse_record_id(&name) {
            records.push(BackupRecord { id: name, path: entry.path(), date, number, is_full });
        }
    }
    records.sort_by(|a, b| {
        let a_date = date_from_id(&a.id).unwrap_or(i64::MIN);
        let b_date = date_from_id(&b.id).unwrap_or(i64::MIN);
        a_date.cmp(&b_date).then(a.number.cmp(&b.number))
    });
    records.reverse();
    Ok(records)
}

fn find_record(id: &str) -> AppResult<BackupRecord> {
    let record = load_records()?.into_iter().find(|item| item.id == id)
        .ok_or_else(|| format!("Резервная запись {id} не найдена."))?;
    Ok(record)
}

fn valid_record_date(date: &str) -> bool {
    let mut parts = date.split('-');
    let day = parts.next().unwrap_or("");
    let month = parts.next().unwrap_or("");
    let year = parts.next().unwrap_or("");
    parts.next().is_none() && day.len() == 2 && month.len() == 2 && year.len() == 4
        && day.chars().all(|c| c.is_ascii_digit())
        && month.chars().all(|c| c.is_ascii_digit())
        && year.chars().all(|c| c.is_ascii_digit())
}

fn record_label(record: &BackupRecord) -> String {
    if record.id.contains("--user-backup") {
        "user-backup".to_owned()
    } else if record.is_full {
        "backup-full (старый формат)".to_owned()
    } else if record.id.ends_with("--auto-update") {
        format!("backup{} — автообновление", record.number)
    } else {
        format!("backup{}", record.number)
    }
}

fn next_user_backup_number(root: &Path, date: &str) -> AppResult<usize> {
    let mut max = None;
    if !root.exists() { return Ok(0); }
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some((record_date, number, _)) = parse_record_id(&name) {
            if name.contains("--user-backup") && record_date == date {
                max = Some(max.unwrap_or(0usize).max(number));
            }
        }
    }
    Ok(max.map_or(0, |number| number + 1))
}

fn parse_record_id(value: &str) -> Option<(String, usize, bool)> {
    if let Some((date, suffix)) = value.split_once("--user-backup") {
        if !valid_record_date(date) { return None; }
        let number = if suffix.is_empty() { 0 } else { suffix.parse::<usize>().ok()? };
        return Some((date.to_owned(), number, true));
    }
    let (date, suffix) = value.split_once("--backup")?;
    if !valid_record_date(date) { return None; }

    // Automatic-update records retain the ordinary backup number and add
    // an origin marker after it: backupN--auto-update.
    let suffix = suffix.strip_suffix("--auto-update").unwrap_or(suffix);

    if let Some(full_number) = suffix.strip_prefix("-full") {
        let number = if full_number.is_empty() { 0 } else { full_number.parse::<usize>().ok()? };
        return Some((date.to_owned(), number, true));
    }

    // Keep recognizing names created by the previous full-backup naming scheme.
    if let Some(number) = suffix.strip_suffix("-full") {
        let number = number.parse::<usize>().ok()?;
        if number == 0 { return None; }
        return Some((date.to_owned(), number, true));
    }

    let number = suffix.parse::<usize>().ok()?;
    if number == 0 { return None; }
    Some((date.to_owned(), number, false))
}

fn next_number(root: &Path, date: &str) -> AppResult<usize> {
    let mut max = 0usize;
    if !root.exists() { return Ok(1); }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if let Some((record_date, number, is_full)) = parse_record_id(&entry.file_name().to_string_lossy()) {
            if record_date == date && !is_full { max = max.max(number); }
        }
    }
    Ok(max + 1)
}

fn read_summary(path: &Path) -> HashMap<String, String> {
    let mut result = HashMap::new();
    let Ok(content) = fs::read_to_string(path) else { return result; };
    for line in content.lines() {
        if let Some(value) = line.strip_prefix("Дата и время завершения: ") {
            result.insert("time".to_owned(), value.split_whitespace().nth(1).unwrap_or(value).to_owned());
        } else if let Some(value) = line.strip_prefix("Дата и время: ") {
            result.entry("time".to_owned()).or_insert_with(|| value.split_whitespace().nth(1).unwrap_or(value).to_owned());
        } else if let Some(value) = line.strip_prefix("PID процесса: ") {
            result.insert("pid".to_owned(), value.to_owned());
        } else if let Some(value) = line.strip_prefix("Итоговый статус: ") {
            result.insert("status".to_owned(), value.to_owned());
        } else if let Some(value) = line.strip_prefix("Сохранено файлов: ") {
            result.insert("saved".to_owned(), value.to_owned());
        }
    }
    result
}

fn read_file_mappings(log_path: &Path) -> AppResult<Vec<(PathBuf, PathBuf)>> {
    let content = fs::read_to_string(log_path)
        .map_err(|e| format!("Не удалось прочитать журнал резервной записи: {e}"))?;
    let mut mappings = Vec::new();
    for line in content.lines() {
        let Some(value) = line.strip_prefix("Файл: ") else { continue; };
        let Some((source, stored)) = value.split_once(" -> ") else { continue; };
        let source: String = serde_json::from_str(source)
            .map_err(|e| format!("Некорректный исходный путь в журнале: {e}"))?;
        let stored: String = serde_json::from_str(stored)
            .map_err(|e| format!("Некорректный путь резервной копии в журнале: {e}"))?;
        let source = PathBuf::from(source);
        let stored = PathBuf::from(stored);
        if !source.is_absolute() || !is_allowed_restore_path(&source) {
            return Err("В журнале обнаружен недопустимый исходный путь для восстановления.".into());
        }
        validate_relative_path(&stored)?;
        mappings.push((source, stored));
    }
    Ok(mappings)
}

fn read_created_paths(log_path: &Path) -> AppResult<Vec<PathBuf>> {
    let content = fs::read_to_string(log_path)
        .map_err(|e| format!("Не удалось прочитать журнал резервной записи: {e}"))?;
    let mut paths = BTreeSet::new();
    for line in content.lines() {
        let Some((_, operation)) = line.split_once("] PLAN: Создание: ") else { continue; };
        let path_value = operation.split(" | category=").next().unwrap_or(operation);
        let path_text: String = serde_json::from_str(path_value)
            .map_err(|e| format!("Некорректный путь созданного файла в журнале: {e}"))?;
        let path = PathBuf::from(path_text);
        if !path.is_absolute() || !is_allowed_restore_path(&path) {
            return Err("В журнале обнаружен недопустимый путь созданного файла.".into());
        }
        paths.insert(path);
    }
    Ok(paths.into_iter().collect())
}

fn canonical_target_path(source: &Path) -> AppResult<PathBuf> {
    let parent = source.parent().ok_or("Не удалось определить каталог исходного файла.")?;
    let canonical_parent = parent.canonicalize()
        .map_err(|error| format!("Не удалось определить каталог {}: {error}", parent.display()))?;
    let name = source.file_name().ok_or("У исходного файла отсутствует имя.")?;
    Ok(canonical_parent.join(name))
}

#[derive(Clone, Copy, Debug)]
struct FileMetadata {
    mode: u32,
    uid: u32,
    gid: u32,
    checksum: u64,
}

fn file_checksum(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn read_file_metadata_map(log_path: &Path) -> AppResult<HashMap<PathBuf, FileMetadata>> {
    let content = fs::read_to_string(log_path)?;
    let mut result = HashMap::new();
    for line in content.lines() {
        let Some(value) = line.strip_prefix("Метаданные: ") else { continue; };
        let Some((path, metadata)) = value.split_once(" -> ") else { continue; };
        let path: String = serde_json::from_str(path)
            .map_err(|error| format!("Некорректный путь метаданных в журнале: {error}"))?;
        let mut fields = metadata.split_whitespace();
        let mode = u32::from_str_radix(fields.next().ok_or("В журнале отсутствует режим файла.")?, 8)?;
        let uid = fields.next().ok_or("В журнале отсутствует UID файла.")?.parse::<u32>()?;
        let gid = fields.next().ok_or("В журнале отсутствует GID файла.")?.parse::<u32>()?;
        let checksum = u64::from_str_radix(fields.next().ok_or("В журнале отсутствует контрольная сумма файла.")?, 16)?;
        if fields.next().is_some() { return Err("Некорректная запись метаданных файла.".into()); }
        let path = PathBuf::from(path);
        if result.insert(path.clone(), FileMetadata { mode, uid, gid, checksum }).is_some() {
            return Err(format!("В журнале повторяются метаданные файла: {}", path.display()).into());
        }
    }
    Ok(result)
}

fn read_file_metadata(log_path: &Path, source: &Path) -> AppResult<Option<FileMetadata>> {
    let content = fs::read_to_string(log_path)?;
    for line in content.lines() {
        let Some(value) = line.strip_prefix("Метаданные: ") else { continue; };
        let Some((path, metadata)) = value.split_once(" -> ") else { continue; };
        let path: String = serde_json::from_str(path)
            .map_err(|error| format!("Некорректный путь метаданных в журнале: {error}"))?;
        if Path::new(&path) != source { continue; }
        let mut fields = metadata.split_whitespace();
        let mode = u32::from_str_radix(fields.next().ok_or("В журнале отсутствует режим файла.")?, 8)?;
        let uid = fields.next().ok_or("В журнале отсутствует UID файла.")?.parse::<u32>()?;
        let gid = fields.next().ok_or("В журнале отсутствует GID файла.")?.parse::<u32>()?;
        let checksum = u64::from_str_radix(fields.next().ok_or("В журнале отсутствует контрольная сумма файла.")?, 16)?;
        if fields.next().is_some() { return Err("Некорректная запись метаданных файла.".into()); }
        return Ok(Some(FileMetadata { mode, uid, gid, checksum }));
    }
    Ok(None)
}

fn restore_file_atomically(path: &Path, content: &[u8], metadata: FileMetadata) -> AppResult<()> {
    if path.components().any(|component| matches!(component, Component::ParentDir)) {
        return Err(format!("Недопустимый путь восстановления: {}", path.display()).into());
    }
    let parent = path.parent().ok_or("Не удалось определить каталог восстанавливаемого файла.")?;
    ensure_safe_restore_parent(parent)?;
    fs::create_dir_all(parent)?;
    ensure_safe_restore_parent(parent)?;
    if let Ok(current) = fs::symlink_metadata(path) {
        if current.file_type().is_symlink() || !current.is_file() {
            return Err(format!("Нельзя восстановить файл поверх небезопасного объекта: {}", path.display()).into());
        }
    }
    let counter = crate::temp_counter::next();
    let name = path.file_name().and_then(|value| value.to_str()).ok_or("Недопустимое имя файла восстановления.")?;
    let temporary = parent.join(format!(".{name}.xkeen-sub-restore-{}-{counter}.tmp", std::process::id()));
    let mut temporary_created = false;
    let result = (|| -> AppResult<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
        temporary_created = true;
        file.write_all(content)?;
        file.sync_all()?;
        drop(file);
        let owner = Command::new("chown").arg(format!("{}:{}", metadata.uid, metadata.gid)).arg("--").arg(&temporary).output()
            .map_err(|error| format!("Не удалось запустить chown для {}: {error}", temporary.display()))?;
        if !owner.status.success() {
            return Err(format!("Не удалось восстановить владельца {}: {}", temporary.display(), String::from_utf8_lossy(&owner.stderr)).into());
        }
        fs::set_permissions(&temporary, fs::Permissions::from_mode(metadata.mode))?;
        if fs::read(&temporary)? != content {
            return Err(format!("Побайтовая проверка временного файла не пройдена: {}", temporary.display()).into());
        }
        fs::rename(&temporary, path)?;
        if fs::read(path)? != content {
            return Err(format!("Побайтовая проверка восстановленного файла не пройдена: {}", path.display()).into());
        }
        let restored = fs::metadata(path)?;
        if restored.mode() & 0o7777 != metadata.mode || restored.uid() != metadata.uid || restored.gid() != metadata.gid {
            return Err(format!("Проверка владельца или прав восстановленного файла не пройдена: {}", path.display()).into());
        }
        Ok(())
    })();
    if let Err(original_error) = &result {
        if temporary_created {
            if let Err(cleanup) = fs::remove_file(&temporary) {
                if cleanup.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("{original_error}; не удалось удалить временный файл {}: {cleanup}", temporary.display()).into());
                }
            }
        }
    }
    result
}

fn is_allowed_restore_path(path: &Path) -> bool {
    let archive = Path::new("/opt/etc/xkeen-sub/old-user-outbound.json");
    let subscriptions = Path::new("/opt/etc/xkeen-sub/sub.json");
    let xray_root = Path::new("/opt/etc/xray/configs");
    if path == archive || path == subscriptions {
        return true;
    }
    let xkeen_root = Path::new("/opt/etc/xkeen-sub");
    let backup_root = Path::new(BACKUP_DIR);
    let has_parent = path.components().any(|component| matches!(component, Component::ParentDir));
    !has_parent && (path.starts_with(xray_root) || (path.starts_with(xkeen_root) && !path.starts_with(backup_root)))
}

fn validate_relative_path(path: &Path) -> AppResult<()> {
    if path.as_os_str().is_empty() || path.is_absolute()
        || path.components().any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("Недопустимый относительный путь: {}", path.display()).into());
    }
    Ok(())
}

fn prune_records(settings: &BackupSettings, active_id: &str) -> AppResult<usize> {
    if settings.mode==RetentionMode::Unlimited { return Ok(0); }
    let records=load_records()?; let today=current_date()?;
    let ordinal=date_from_id(&format!("{today}--backup1")).ok_or("Не удалось определить текущую календарную дату.")?;
    let mut removed=0usize; let mut grouped:BTreeMap<String,Vec<BackupRecord>>=BTreeMap::new();
    for record in records {
        if record.id == active_id || is_active_record(&record) {
            grouped.entry(record.date.clone()).or_default().push(record);
            continue;
        }
        if !is_complete_backup_record(&record) {
            fs::remove_dir_all(&record.path)?;
            removed += 1;
            continue;
        }
        let age = ordinal.saturating_sub(date_from_id(&record.id).unwrap_or(i64::MIN));
        if age >= AUTOMATIC_RETENTION_DAYS {
            fs::remove_dir_all(&record.path)?;
            removed += 1;
        } else {
            grouped.entry(record.date.clone()).or_default().push(record);
        }
    }
    for (_,mut day) in grouped {
        day.sort_by_key(|r|(read_summary(&r.path.join("log.txt")).get("time").cloned().unwrap_or_default(),r.id.clone()));
        let limit=settings.daily_limit.max(MIN_DAILY_LIMIT);
        if day.len()<=limit { continue; }
        let mut keep=HashSet::new();
        if let Some(first_auto)=day.iter().filter(|r| !r.is_full && is_complete_backup_record(r)).min_by_key(|r| r.number) {
            keep.insert(first_auto.id.clone());
        } else if let Some(first)=day.first() {
            keep.insert(first.id.clone());
        }
        for r in &day {
            if r.is_full || r.id==active_id || is_active_or_incomplete_record(r) { keep.insert(r.id.clone()); }
        }
        for r in day.iter().rev(){if keep.len()>=limit{break;}keep.insert(r.id.clone());}
        for r in day {
            if r.id!=active_id && !is_active_or_incomplete_record(&r) && !keep.contains(&r.id) {
                fs::remove_dir_all(&r.path)?; removed+=1;
            }
        }
    }
    Ok(removed)
}

fn is_complete_backup_record(record: &BackupRecord) -> bool {
    if read_full_snapshot_file_count(&record.path.join("log.txt")).is_some() {
        return true;
    }
    let status = read_summary(&record.path.join("log.txt"))
        .get("status").cloned().unwrap_or_default();
    matches!(status.as_str(), "РЕЗЕРВНАЯ КОПИЯ СОЗДАНА" | "ПОЛНЫЙ БЭКАП СОЗДАН" | "УСПЕШНО")
}

fn is_retention_protected(record: &BackupRecord, records: &[BackupRecord]) -> AppResult<bool> {
    let today = current_date()?;
    let today_ordinal = date_from_id(&format!("{today}--backup1"))
        .ok_or("Не удалось определить текущую календарную дату.")?;
    let age = today_ordinal.saturating_sub(date_from_id(&record.id).unwrap_or(i64::MIN));
    if age >= AUTOMATIC_RETENTION_DAYS || !is_complete_backup_record(record) { return Ok(false); }
    if record.is_full { return Ok(true); }
    let first = records.iter()
        .filter(|item| item.date == record.date && !item.is_full && is_complete_backup_record(item))
        .min_by_key(|item| item.number);
    Ok(first.map(|item| item.id.as_str()) == Some(record.id.as_str()))
}

fn is_active_or_incomplete_record(record: &BackupRecord) -> bool {
    // Incomplete records are protected only while their creating process is
    // still alive. A crashed, abandoned record must not bypass retention forever.
    is_active_record(record)
}

fn is_active_record(record: &BackupRecord) -> bool {
    let summary = read_summary(&record.path.join("log.txt"));
    let Some(pid) = summary.get("pid").and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };
    if Path::new("/proc").is_dir() {
        matches!(fs::read_to_string(format!("/proc/{pid}/comm")), Ok(name) if name.trim() == "xkeen-sub")
    } else {
        summary.get("status").map(String::as_str) == Some("ВЫПОЛНЯЕТСЯ")
    }
}

fn current_date() -> AppResult<String> {
    run_date("%d-%m-%Y")
}

fn current_time() -> AppResult<String> {
    run_date("%H:%M:%S")
}

fn run_date(format: &str) -> AppResult<String> {
    let output = Command::new("date").arg(format!("+{format}")).output()?;
    if !output.status.success() {
        return Err("Не удалось получить локальные дату и время системными средствами.".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn date_from_id(id: &str) -> Option<i64> {
    let (date, _, _) = parse_record_id(id)?;
    let mut parts = date.split('-');
    let day = parts.next()?.parse::<i64>().ok()?;
    let month = parts.next()?.parse::<i64>().ok()?;
    let year = parts.next()?.parse::<i64>().ok()?;
    if !(1..=31).contains(&day) || !(1..=12).contains(&month) || !(1970..=9999).contains(&year) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let adjusted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * adjusted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

#[cfg(test)]
mod tests {
    use super::{days_from_civil, file_checksum, is_allowed_restore_path, is_full_snapshot_path, parse_mode, parse_record_id, read_full_snapshot_file_count, read_full_snapshot_version, is_full_snapshot_path_for_version, record_label, validate_relative_path, BackupRecord, BackupSettings, RetentionMode};
    use std::path::Path;

    #[test]
    fn full_snapshot_versions_keep_old_scope_and_include_auto_update_in_v2() {
        let path = std::env::temp_dir().join(format!("xkeen-sub-snapshot-version-{}.log", std::process::id()));
        std::fs::write(&path, "[2026-12-08 12:00:00] SNAPSHOT: FULL_V1 files=4\n").unwrap();
        assert_eq!(read_full_snapshot_version(&path), Some(1));
        assert_eq!(read_full_snapshot_file_count(&path), Some(4));
        let auto_update = Path::new("/opt/etc/xkeen-sub/auto-update.json");
        assert!(!is_full_snapshot_path_for_version(auto_update, 1));
        std::fs::write(&path, "[2026-12-08 12:00:00] SNAPSHOT: FULL_V2 files=5\n").unwrap();
        assert_eq!(read_full_snapshot_version(&path), Some(2));
        assert_eq!(read_full_snapshot_file_count(&path), Some(5));
        assert!(is_full_snapshot_path_for_version(auto_update, 2));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn recognizes_full_snapshot_marker_in_timestamped_journal_event() {
        let path = std::env::temp_dir().join(format!("xkeen-sub-full-snapshot-test-{}.log", std::process::id()));
        std::fs::write(&path, "[18-11-2026 18:00:00] SNAPSHOT: FULL_V1 files=7\n").unwrap();
        assert_eq!(read_full_snapshot_file_count(&path), Some(7));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn parses_daily_backup_ids() {
        assert_eq!(parse_record_id("14-11-2026--backup3"), Some(("14-11-2026".to_owned(), 3, false)));
        assert_eq!(parse_record_id("14-11-2026--backup3--auto-update"), Some(("14-11-2026".to_owned(), 3, false)));
        assert_eq!(parse_record_id("14-11-2026--backup-full"), Some(("14-11-2026".to_owned(), 0, true)));
        assert_eq!(parse_record_id("14-11-2026--backup-full1"), Some(("14-11-2026".to_owned(), 1, true)));
        assert_eq!(parse_record_id("14-11-2026--user-backup"), Some(("14-11-2026".to_owned(), 0, true)));
        assert_eq!(parse_record_id("14-11-2026--user-backup1"), Some(("14-11-2026".to_owned(), 1, true)));
        assert_eq!(parse_record_id("14-11-2026--backup4-full"), Some(("14-11-2026".to_owned(), 4, true)));
        assert_eq!(parse_record_id("14-11-2026--backup0"), None);
        assert_eq!(parse_record_id("../backup1"), None);
    }

    #[test]
    fn labels_automatic_update_backups_in_the_menu() {
        let record = BackupRecord {
            id: "20-11-2026--backup1--auto-update".to_owned(),
            path: Path::new("/tmp/backup").to_path_buf(),
            date: "20-11-2026".to_owned(),
            number: 1,
            is_full: false,
        };
        assert_eq!(record_label(&record), "backup1 — автообновление");

        let regular = BackupRecord {
            id: "20-11-2026--backup2".to_owned(),
            path: Path::new("/tmp/backup").to_path_buf(),
            date: "20-11-2026".to_owned(),
            number: 2,
            is_full: false,
        };
        assert_eq!(record_label(&regular), "backup2");
    }

    #[test]
    fn computes_calendar_day_ordinals() {
        assert_eq!(days_from_civil(2026, 11, 14) - days_from_civil(2026, 11, 13), 1);
        assert_eq!(days_from_civil(2026, 1, 1) - days_from_civil(2025, 12, 31), 1);
    }


    #[test]
    fn default_backup_settings_keep_backups_enabled_with_safe_minimums() {
        let settings = BackupSettings::default();
        assert_eq!(settings.daily_limit, 10);
        assert_eq!(settings.mode, RetentionMode::Automatic);
    }

    #[test]
    fn full_snapshot_paths_are_limited_to_managed_configuration_roots() {
        assert!(is_full_snapshot_path(Path::new("/opt/etc/xray/configs/04_outbounds.json")));
        assert!(is_full_snapshot_path(Path::new("/opt/etc/xray/configs/manager/state.json")));
        assert!(is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/sub.json")));
        assert!(is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/baseline/sub1.json")));
        assert!(is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/old-user-outbound.json")));
        assert!(is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/blacklist.json")));
        assert!(is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/auto-update.json")));
        assert!(!is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/backup/record/blacklist.json")));
        assert!(!is_full_snapshot_path(Path::new("/opt/etc/xray/configs/backups/04_outbounds.json.auto-backup")));
        assert!(!is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/backup/record/file.json")));
        assert!(!is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/backup-settings.json")));
        assert!(!is_full_snapshot_path(Path::new("/opt/etc/xkeen-sub/config.json")));
        assert!(!is_full_snapshot_path(Path::new("/etc/passwd")));
        assert!(!is_full_snapshot_path(Path::new("/opt/etc/xray/configs/../passwd")));
    }

    fn restore_paths_are_limited_to_update_managed_locations() {
        assert!(is_allowed_restore_path(Path::new("/opt/etc/xray/configs/04_outbounds.json")));
        assert!(is_allowed_restore_path(Path::new("/opt/etc/xkeen-sub/baseline/sub1--Germany.json")));
        assert!(is_allowed_restore_path(Path::new("/opt/etc/xkeen-sub/old-user-outbound.json")));
        assert!(is_allowed_restore_path(Path::new("/opt/etc/xkeen-sub/sub.json")));
        assert!(is_allowed_restore_path(Path::new("/opt/etc/xkeen-sub/backup-settings.json")));
        assert!(!is_allowed_restore_path(Path::new("/opt/etc/xkeen-sub/backup/14-11-2026--backup1/file.json")));
        assert!(!is_allowed_restore_path(Path::new("/etc/passwd")));
        assert!(!is_allowed_restore_path(Path::new("/opt/etc/xray/configs/../passwd")));
    }

    #[test]
    fn backup_checksum_detects_corrupted_contents() {
        assert_eq!(file_checksum(b"original"), file_checksum(b"original"));
        assert_ne!(file_checksum(b"original"), file_checksum(b"corrupted"));
    }

    #[test]
    fn parses_only_supported_retention_modes() {
        assert_eq!(parse_mode("auto").unwrap(), RetentionMode::Automatic);
        assert_eq!(parse_mode("unlimited").unwrap(), RetentionMode::Unlimited);
        assert!(parse_mode("off").is_err());
    }

    #[test]
    fn rejects_paths_that_escape_backup_directory() {
        assert!(validate_relative_path(Path::new("../outside")).is_err());
        assert!(validate_relative_path(Path::new("/absolute")).is_err());
        assert!(validate_relative_path(Path::new("opt/etc/file.json")).is_ok());
    }
}


impl Drop for BackupSession {
    fn drop(&mut self) {
        if self.ephemeral {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn show_record_cli(id: &str) -> AppResult<()> {
    let record = find_record(id)?;
    let summary = read_summary(&record.path.join("log.txt"));
    title("РЕЗЕРВНАЯ КОПИЯ");
    info(&format!("ID: {}", record.id));
    info(&format!("Дата: {}", record.date));
    info(&format!("Время: {}", summary.get("time").map(String::as_str).unwrap_or("неизвестно")));
    info(&format!("Статус: {}", summary.get("status").map(String::as_str).unwrap_or("неизвестно")));
    info(&format!("Сохранено файлов: {}", summary.get("saved").map(String::as_str).unwrap_or("?")));
    Ok(())
}

fn show_log_cli(id: &str) -> AppResult<()> {
    let record = find_record(id)?;
    println!("{}", fs::read_to_string(record.path.join("log.txt"))?);
    Ok(())
}

fn show_files_cli(id: &str) -> AppResult<()> {
    let record = find_record(id)?;
    let log_path = record.path.join("log.txt");
    let files = read_file_mappings(&log_path)?;
    let created = read_created_paths(&log_path)?;
    if files.is_empty() && created.is_empty() {
        info("В этой резервной записи нет файловых операций.");
    } else {
        for (source, stored) in files {
            info_prefix(&source.display().to_string(), &format!("сохранён в копии как {}.", stored.display()));
        }
        for path in created {
            info_prefix(&path.display().to_string(), "будет удалён при восстановлении — файл создан обновлением.");
        }
    }
    Ok(())
}

fn restore_record_cli(id: &str) -> AppResult<()> {
    let record = find_record(id)?;
    restore_record(&record, true)
}

fn delete_record_cli(id: &str) -> AppResult<()> {
    let _lock = crate::update_lock::FileLock::acquire("/opt/var/run/xkeen-sub-update.lock")?
        .ok_or("Сейчас выполняется обновление или другая операция. Повторите удаление позже.")?;
    let record = find_record(id)?;
    if is_active_record(&record) {
        return Err("Нельзя удалить резервную запись, пока она используется работающей операцией.".into());
    }
    let records = load_records()?;
    if is_retention_protected(&record, &records)? {
        return Err("Эта точка защищена в течение трёх дней. Для принудительного удаления используйте backup clear --yes.".into());
    }
    fs::remove_dir_all(&record.path)?;
    success(&format!("Резервная запись {id} удалена."));
    Ok(())
}

fn ensure_safe_restore_parent(parent: &Path) -> AppResult<()> {
    // Entware may expose /opt as a symlink to its mounted storage. Treat the
    // canonical /opt target as the trusted root, but reject symlinks below it.
    let opt_root = Path::new("/opt").canonicalize()
        .map_err(|error| format!("Не удалось определить каталог Entware /opt: {error}"))?;
    let relative = parent.strip_prefix("/opt")
        .map_err(|_| format!("Каталог восстановления находится вне /opt: {}", parent.display()))?;
    let mut current = opt_root;
    for component in relative.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(format!("Недопустимый компонент каталога восстановления: {}", parent.display()).into());
        }
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(format!("Небезопасный каталог восстановления: {}", current.display()).into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Не удалось проверить каталог {}: {error}", current.display()).into()),
        }
    }
    Ok(())
}

