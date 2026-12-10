use thiserror::Error;

#[derive(Debug, Error)]
pub enum DictError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("parse error at line {line}: {msg}")]
    Parse { line: usize, msg: String },
    #[error("fst error: {0}")]
    Fst(#[from] fst::Error),
    #[error("invalid dictionary: {0}")]
    Format(String),
}

pub type Result<T> = std::result::Result<T, DictError>;
