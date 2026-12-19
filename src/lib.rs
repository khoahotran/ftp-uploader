//! ftp-uploader: upload files to a plain-FTP server, configured by `FTPU_*` environment variables.

pub mod cli;
pub mod config;
pub mod env;
pub mod expand;
pub mod ftp;
pub mod proxy;
pub mod uploader;
pub mod url;
#[cfg(test)]
mod testutil;
