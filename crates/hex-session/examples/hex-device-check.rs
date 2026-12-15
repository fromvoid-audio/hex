//! SDK helper. Inspection never executes the package. Only explicit local
//! build probes run author code, in a disposable process and library directory.
use hex_session::package_ingress::{
    InstallOutcome, PendingDeviceInstall, activate_installed, discover_installed_packages,
};
use std::collections::BTreeSet;
use std::path::Path;

fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("expected package path")?;
    if path == "--probe-local-kit" {
        let root = fresh_directory(args.next())?;
        return probe_kit(&root, args);
    }
    let package = inspect(Path::new(&path))?;
    if let Some(flag) = args.next() {
        if flag != "--probe-local-build" {
            return Err("unknown option".into());
        }
        let root = fresh_directory(args.next())?;
        if args.next().is_some() {
            return Err("unexpected extra arguments".into());
        }
        probe(package, &root)?;
    }
    Ok(())
}

fn fresh_directory(path: Option<std::ffi::OsString>) -> Result<std::path::PathBuf, String> {
    let root = std::path::PathBuf::from(path.ok_or("expected temporary directory")?);
    if root.try_exists().map_err(|e| e.to_string())? {
        return Err("expected a fresh probe directory".into());
    }
    Ok(root)
}

fn probe_kit(root: &Path, args: impl Iterator<Item = std::ffi::OsString>) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    let mut key = None;
    for path in args {
        let package = inspect(Path::new(&path))?;
        if !ids.insert(package.type_id().to_owned()) {
            return Err("duplicate package id".into());
        }
        if key.get_or_insert_with(|| package.public_key().to_owned()) != package.public_key() {
            return Err("different signing keys in kit".into());
        }
        probe(package, root)?;
    }
    if ids.is_empty()
        || discover_installed_packages(root)?
            .into_iter()
            .map(|entry| entry.type_id)
            .collect::<BTreeSet<_>>()
            != ids
    {
        return Err("incomplete package kit".into());
    }
    Ok(())
}

fn inspect(path: &Path) -> Result<PendingDeviceInstall, String> {
    let package = PendingDeviceInstall::inspect(path).map_err(|e| e.to_string())?;
    println!(
        "{} · {} · {}",
        package.type_id(),
        package.publisher(),
        package.public_key()
    );
    Ok(package)
}

fn probe(package: PendingDeviceInstall, root: &Path) -> Result<(), String> {
    let InstallOutcome::Installed(record) =
        package.install_approved(root).map_err(|e| e.to_string())?
    else {
        return Err("unexpected existing device".into());
    };
    activate_installed(root, &record)?;
    let id =
        hex_lattice_contract::DeviceTypeId::new(&record.type_id).map_err(|_| "invalid type id")?;
    if let Some(Err(message)) =
        hex_devices::installed_presentation(id).and_then(|device| device.panel.as_ref())
    {
        return Err(format!("invalid device panel · {message}"));
    }
    Ok(())
}
