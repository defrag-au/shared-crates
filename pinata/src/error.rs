use http_client::HttpError;
use std::{error::Error, fmt};

#[cfg(feature = "worker")]
use worker_stack::worker;

#[derive(Debug, Default)]
pub enum PinataError {
    #[default]
    Unknown,
    Request(HttpError),
    /// An upload was asked of a client made without a JWT.
    NoJwt,
    /// Pinata answered an upload with a non-2xx status; the body says why.
    Rejected {
        status: u16,
        body: String,
    },
    /// Pinata's answer was not the shape expected.
    Decode(String),
}

impl Error for PinataError {}

impl fmt::Display for PinataError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Unknown => write!(f, "Unknown Pinata api error"),
            Self::Request(err) => write!(f, "Pinata request fail: {err:?}"),
            Self::NoJwt => write!(f, "Pinata upload needs a JWT (PinataApi::with_jwt)"),
            Self::Rejected { status, body } => write!(f, "Pinata refused ({status}): {body}"),
            Self::Decode(message) => write!(f, "Pinata answer not understood: {message}"),
        }
    }
}

impl From<HttpError> for PinataError {
    fn from(err: HttpError) -> Self {
        Self::Request(err)
    }
}

#[cfg(feature = "worker")]
impl From<PinataError> for worker::Error {
    fn from(err: PinataError) -> Self {
        Self::RustError(err.to_string())
    }
}
