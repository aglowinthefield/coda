//! slskd's file API: deleting a folder under its downloads directory.
//!
//! slskd only answers these calls when it runs with
//! `remote_file_management: true`; otherwise every one is a 403.

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::gate::SlskdWriter;

/// What slskd did with a `DELETE .../files/downloads/directories/{dir}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryDelete {
    Deleted,
    /// Nothing at that path: already gone.
    Missing,
    /// slskd refused: `remote_file_management` is off, or the path is
    /// outside the downloads directory.
    Forbidden,
}

impl SlskdWriter {
    /// Delete `relative` (a path under slskd's downloads directory, `/`
    /// separated) with everything in it.  `Err` when no spelling of the
    /// path can be sent (see [`directory_param`]) or the call fails.
    pub async fn delete_download_directory(&self, relative: &str) -> Result<DirectoryDelete> {
        let param = directory_param(relative)
            .with_context(|| format!("no base64 spelling of {relative:?} without '/'"))?;
        let c = self.client();
        let resp = c
            .client
            .delete(format!(
                "{}/api/v0/files/downloads/directories/{param}",
                c.base_url
            ))
            .header("X-API-Key", &c.api_key)
            .send()
            .await
            .context("DELETE /api/v0/files/downloads/directories/{dir}")?;
        Ok(match resp.status().as_u16() {
            404 => DirectoryDelete::Missing,
            403 => DirectoryDelete::Forbidden,
            _ => {
                resp.error_for_status()
                    .context("delete directory (status)")?;
                DirectoryDelete::Deleted
            }
        })
    }
}

/// The path segment slskd decodes back to `relative`: standard base64,
/// percent-encoded.  A `/` in the base64 cannot be sent: ASP.NET leaves
/// `%2F` undecoded in the route value and slskd 0.26's `FromBase64` throws
/// (a 500, checked live with `coda/1586-543f19bd Have You Ever Been...¿`).
/// slskd resolves the path before using it, so `./coda/x` names the same
/// folder as `coda/x`; each `./` moves the bytes two places along base64's
/// three-byte groups, so the three prefixes cover every alignment.  `None`
/// when all three still contain a `/`.
fn directory_param(relative: &str) -> Option<String> {
    ["", "./", "././"].iter().find_map(|prefix| {
        let b64 = STANDARD.encode(format!("{prefix}{relative}"));
        (!b64.contains('/')).then(|| b64.replace('+', "%2B").replace('=', "%3D"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(param: &str) -> String {
        let b64 = param.replace("%2B", "+").replace("%3D", "=");
        String::from_utf8(STANDARD.decode(b64).unwrap()).unwrap()
    }

    #[test]
    fn plain_path_is_sent_as_is() {
        let p = directory_param("coda/1989-25af4b10 woopheadclrms - 2020 - Hidden II").unwrap();
        assert_eq!(
            p,
            "Y29kYS8xOTg5LTI1YWY0YjEwIHdvb3BoZWFkY2xybXMgLSAyMDIwIC0gSGlkZGVuIElJ"
        );
    }

    #[test]
    fn plus_and_padding_are_percent_encoded() {
        let p = directory_param("coda/1058-7fae8315 小籠包 (2025)").unwrap();
        assert_eq!(p, "Y29kYS8xMDU4LTdmYWU4MzE1IOWwj%2BexoOWMhSAoMjAyNSk%3D");
    }

    #[test]
    fn a_slash_in_the_base64_shifts_to_a_dot_slash_spelling() {
        let dir = "coda/1586-543f19bd Have You Ever Been...¿";
        assert!(STANDARD.encode(dir).contains('/'));
        let p = directory_param(dir).unwrap();
        assert!(!p.contains('/'));
        assert_eq!(decoded(&p), format!("./{dir}"));
    }

    #[test]
    fn no_spelling_when_every_alignment_has_a_slash() {
        // Four `?` (low six bits all set) put a 63 in every alignment.
        assert_eq!(directory_param("coda/1-0000000a ????"), None);
    }
}
