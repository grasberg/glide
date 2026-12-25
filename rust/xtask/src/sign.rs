//! Signs files as Neonex AB with Azure Trusted Signing, and checks the result.

use crate::{entries, files_in, on_path, run, Result, TempDir};
use std::path::{Path, PathBuf};
use std::process::Command;

const ENDPOINT: &str = "https://neu.codesigning.azure.net/";
const ACCOUNT: &str = "grasberg-office-signing";
const PROFILE: &str = "grasberg-office";
const TIMESTAMP: &str = "http://timestamp.acs.microsoft.com";
const PUBLISHER: &str = "Neonex AB";

/// Only the Azure CLI sign-in may be used, so a build never signs with an account by accident.
const OTHER_SIGN_INS: [&str; 8] = [
    "ManagedIdentityCredential",
    "WorkloadIdentityCredential",
    "SharedTokenCacheCredential",
    "VisualStudioCredential",
    "VisualStudioCodeCredential",
    "AzurePowerShellCredential",
    "AzureDeveloperCliCredential",
    "InteractiveBrowserCredential",
];

pub struct Signer {
    signtool: PathBuf,
    dlib: PathBuf,
}

impl Signer {
    /// Finds the signing tools, so a missing one is noticed before the long build.
    pub fn find() -> Result<Self> {
        let signtool = on_path(&["signtool.exe"])
            .or_else(|| {
                entries(Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin"))
                    .into_iter()
                    .rev()
                    .map(|version| version.join("x64").join("signtool.exe"))
                    .find(|file| file.is_file())
            })
            .ok_or("signtool.exe not found. Install the Windows SDK Signing Tools.")?;
        let local = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA isn't set")?;
        let tools = Path::new(&local).join(r"Microsoft\MicrosoftArtifactSigningClientTools");
        let dlib = files_in(&tools)
            .into_iter()
            .rev()
            .find(|file| is_x64_dlib(file))
            .ok_or_else(|| {
                format!(
                    "Azure.CodeSigning.Dlib.dll not found in {}",
                    tools.display()
                )
            })?;
        Ok(Self { signtool, dlib })
    }

    pub fn sign(&self, files: &[PathBuf]) -> Result<()> {
        println!("Signing {} file(s) as {PUBLISHER}...", files.len());
        let temp = TempDir::new("glide-sign")?;
        let metadata = temp.0.join("metadata.json");
        std::fs::write(&metadata, metadata_json())
            .map_err(|e| format!("Couldn't write {}: {e}", metadata.display()))?;

        let mut signtool = Command::new(&self.signtool);
        signtool
            .args([
                "sign", "/v", "/fd", "SHA256", "/tr", TIMESTAMP, "/td", "SHA256", "/dlib",
            ])
            .arg(&self.dlib)
            .arg("/dmdf")
            .arg(&metadata)
            .args(files);
        // The signing library runs `az` itself. Never fetch an unpinned remote CLI into the
        // production signing context — require `az` on PATH.
        if on_path(&["az.cmd", "az.exe"]).is_none() {
            return Err("The Azure CLI (az) isn't on PATH. Install Azure CLI and run `az login` before signing.".into());
        }
        run("signtool", &mut signtool)?;
        files.iter().try_for_each(|file| self.verify(file))
    }

    /// Valid, timestamped and signed by us. `/tw` makes a missing timestamp a failure.
    fn verify(&self, file: &Path) -> Result<()> {
        let output = Command::new(&self.signtool)
            .args(["verify", "/pa", "/tw", "/v"])
            .arg(file)
            .output()
            .map_err(|e| format!("signtool couldn't start: {e}"))?;
        let text = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let errors = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "The signature on {} isn't valid:\n{text}{errors}",
                file.display()
            ));
        }
        match signer(&text) {
            Some(PUBLISHER) => {
                println!("  Signed: {}", file.display());
                Ok(())
            }
            other => Err(format!(
                "{} is signed by {}, not {PUBLISHER}",
                file.display(),
                other.unwrap_or("someone unknown")
            )),
        }
    }
}

fn is_x64_dlib(file: &Path) -> bool {
    file.file_name()
        .is_some_and(|n| n == "Azure.CodeSigning.Dlib.dll")
        && file.components().any(|part| part.as_os_str() == "x64")
}

#[cfg(test)]
fn az_shim(uvx: &Path) -> Result<String> {
    let text = uvx.display().to_string();
    if text.contains('"') || text.contains('\r') || text.contains('\n') {
        return Err("uvx path contains disallowed characters for a batch shim".into());
    }
    let escaped = text.replace('%', "%%");
    Ok(format!(
        "@echo off\r\n\"{escaped}\" --python 3.12 --from azure-cli az %*\r\n"
    ))
}

fn metadata_json() -> String {
    serde_json::json!({
        "Endpoint": ENDPOINT,
        "CodeSigningAccountName": ACCOUNT,
        "CertificateProfileName": PROFILE,
        "ExcludeCredentials": OTHER_SIGN_INS,
    })
    .to_string()
}

/// Whose certificate signed the file: the last one in the chain that `signtool verify /v` prints,
/// before the chain of the timestamp.
fn signer(output: &str) -> Option<&str> {
    output
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "Signing Certificate Chain:")
        .take_while(|line| !line.starts_with("The signature is timestamped"))
        .filter_map(|line| line.strip_prefix("Issued to: "))
        .last()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAIN: &str = "
Signing Certificate Chain:
    Issued to: A Root
    Issued by: A Root
            Issued to: Neonex AB
            Issued by: An Issuer

The signature is timestamped: Mon Dec 21 23:46:07 2026
Timestamp Verified by:
    Issued to: A Timestamp Authority
    Issued by: A Root
";

    #[test]
    fn the_signer_is_the_last_certificate_before_the_timestamp() {
        assert_eq!(signer(CHAIN), Some("Neonex AB"));
        assert_eq!(signer("SignTool Error: No signature found."), None);
        // A name in the timestamp's chain, or an issuer's name, isn't the signer
        let other = CHAIN.replace("Issued to: Neonex AB", "Issued to: Someone Else");
        assert_eq!(
            signer(&other.replace("A Timestamp Authority", PUBLISHER)),
            Some("Someone Else")
        );
    }

    #[test]
    fn only_the_azure_cli_can_sign_in() {
        let json: serde_json::Value = serde_json::from_str(&metadata_json()).unwrap();
        assert_eq!(json["Endpoint"], ENDPOINT);
        assert_eq!(json["CodeSigningAccountName"], ACCOUNT);
        assert_eq!(json["CertificateProfileName"], PROFILE);
        let excluded = json["ExcludeCredentials"].as_array().unwrap();
        assert_eq!(excluded.len(), 8);
        assert!(!excluded.iter().any(|name| name == "AzureCliCredential"));
    }

    #[test]
    fn the_64_bit_library_is_chosen() {
        assert!(is_x64_dlib(Path::new(
            r"C:\t\bin\x64\Azure.CodeSigning.Dlib.dll"
        )));
        assert!(!is_x64_dlib(Path::new(
            r"C:\t\bin\x86\Azure.CodeSigning.Dlib.dll"
        )));
        assert!(!is_x64_dlib(Path::new(r"C:\t\bin\x64\Other.dll")));
    }

    #[test]
    fn the_shim_quotes_and_escapes_the_path() {
        let shim = az_shim(Path::new(r"C:\Users\A%20B\uvx.exe")).unwrap();
        assert!(shim.contains("\r\n\"C:\\Users\\A%%20B\\uvx.exe\" --python 3.12 --from azure-cli az %*\r\n"));
        assert!(az_shim(Path::new("C:\\Bad\"Path\\uvx.exe")).is_err());
    }
}
