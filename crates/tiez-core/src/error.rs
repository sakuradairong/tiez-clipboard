use serde::{Serialize, Serializer};
use std::fmt;

#[derive(Debug)]
pub enum AppError {
    Database(String),
    IO(String),
    Network(String),
    Internal(String),
    Validation(String),
    Encryption(String),
}

impl std::error::Error for AppError {}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (message, fallback) = match self {
            Self::Database(e) => (e, "无法读写历史库，请检查磁盘空间和数据目录权限。"),
            Self::IO(e) => (e, "无法读写文件，请检查目录权限和文件占用。"),
            Self::Network(e) => (e, "请求失败，请检查网络和服务设置。"),
            Self::Internal(e) => (e, "操作未完成，请刷新后重试。"),
            Self::Validation(e) => (e, "操作条件已变化，请核对内容后重试。"),
            Self::Encryption(e) => (e, "无法访问受保护的数据，请核对当前 Windows 用户。"),
        };
        // Contextual messages already describe the operation and the next step.
        // Never pass through a foreign diagnostic or a multi-line trace.
        let safe = message.len() <= 1536 && message.contains(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
            && !message.contains(char::is_control);
        f.write_str(if safe { message } else { fallback })
    }
}

// All clients get exactly the same user-facing text.
impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

// Library diagnostics can include SQL, paths, clipboard formats or input
// fragments. Translate the category at the boundary, never the raw message.
impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode::*;
        match err {
            rusqlite::Error::QueryReturnedNoRows => Self::Validation("记录已更改或移除，请刷新后重试。".into()),
            _ => Self::Database(match err.sqlite_error_code() {
                Some(DatabaseBusy | DatabaseLocked) => "历史库正被占用，请稍后重试。",
                Some(DiskFull) => "磁盘空间不足，请腾出空间后重试。",
                Some(ReadOnly | PermissionDenied | CannotOpen) => "无法访问历史库，请检查数据目录和读写权限。",
                Some(DatabaseCorrupt | NotADatabase) => "无法识别历史库，请保留原文件并检查可用的备份。",
                Some(ConstraintViolation) => "数据存在冲突，请刷新后重试。",
                _ => "历史库操作失败，请检查磁盘空间和数据目录权限。",
            }.into()),
        }
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        use std::io::ErrorKind::*;
        Self::IO(match err.kind() {
            NotFound => "找不到文件或目录，请重新选择。",
            AlreadyExists => "同名文件已存在，请使用其他名称。",
            PermissionDenied => "无法访问文件，请检查权限和文件占用。",
            StorageFull => "磁盘空间不足，请腾出空间后重试。",
            UnexpectedEof | InvalidData => "文件不完整或格式无效，请核对来源。",
            _ => "文件操作失败，请检查目录权限、文件占用和磁盘空间。",
        }.into())
    }
}

impl<T> From<std::sync::PoisonError<T>> for AppError {
    fn from(_: std::sync::PoisonError<T>) -> Self {
        Self::Internal("当前操作状态异常，请重新启动 TieZ 后重试。".into())
    }
}

impl From<String> for AppError {
    fn from(err: String) -> Self {
        // Older repository APIs mix business conflicts with driver errors.
        // Only authored, fixed messages can cross this boundary.
        use crate::infrastructure::repository::clipboard_repo::{SYNC_ATTACHMENT_RETAINED, SYNC_ATTACHMENT_UNVERIFIED};
        match err.as_str() {
            "Clipboard entry changed during the tag edit" | "Existing clipboard tags are inconsistent" =>
                Self::Validation("条目或标签已更改，请刷新后重试。".into()),
            "Tag name must not be empty" => Self::Validation("请输入标签名称。".into()),
            "Use a tag edit to remove clipboard protection" =>
                Self::Validation("请在标签编辑器中确认是否移除保护。".into()),
            "Could not protect sensitive clipboard content" =>
                Self::Encryption("无法保护敏感内容，已停止保存。".into()),
            "Protected clipboard content could not be read; row was preserved"
            | "failed to decrypt clipboard content; row was preserved"
            | "failed to decrypt clipboard preview; row was preserved" =>
                Self::Encryption("无法读取受保护的内容，已保留原记录。".into()),
            "条目无法读取或已更改，请刷新后重新打开标签编辑器。"
            | "两份标签无法核对，已保留当前保护状态。"
            | "标签编辑期间条目或保护状态已更改，请刷新后重试。"
            | "全局标签或关联条目已更改，请刷新后重试。"
            | "读取历史搜索结果失败，请稍后重试。"
            | "无法核对附件目录。"
            | "无法确认附件引用的真实路径，文件已保留。"
            | "旧同步图片的文件来源无法确认。"
            | "条目已更改或移除，请刷新后重试置顶。"
            | "无法读取受保护的条目，请保留记录并重试。"
            | "核对附件期间历史已变化或无法确认，已保留文件，请稍后重试。"
            | "无法核对同步删除记录，请稍后重试。"
            | "无法读取其他历史的附件引用。"
            | "无法核对待删除历史的附件引用。"
            | SYNC_ATTACHMENT_RETAINED | SYNC_ATTACHMENT_UNVERIFIED => Self::Validation(err),
            "database is locked" | "database table is locked" => Self::Database("历史库正被占用，请稍后重试。".into()),
            _ => Self::Internal("操作失败，请刷新后重试，并检查数据目录权限和剩余空间。".into()),
        }
    }
}

impl From<arboard::Error> for AppError {
    fn from(_: arboard::Error) -> Self {
        Self::Internal("无法访问剪贴板，请检查内容格式或稍后重试。".into())
    }
}

impl From<image::ImageError> for AppError {
    fn from(_: image::ImageError) -> Self {
        Self::IO("图片读写失败，请检查图片格式、尺寸和文件权限。".into())
    }
}

pub type AppResult<T> = Result<T, AppError>;
