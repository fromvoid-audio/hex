//! SDK helper. Inspection never executes the package. Only the explicit local
//! build probe runs author code, in a disposable process and library directory.
use hex_session::package_ingress::{InstallOutcome, PendingDeviceInstall, activate_installed};
use std::path::Path;

fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("expected package path")?;
    let package = PendingDeviceInstall::inspect(Path::new(&path)).map_err(|e| e.to_string())?;
    println!(
        "{} · {} · {}",
        package.type_id(),
        package.publisher(),
        package.public_key()
    );
    if let Some(flag) = args.next() {
        if flag != "--probe-local-build" {
            return Err("unknown option".into());
        }
        let root = args.next().ok_or("expected temporary directory")?;
        let root = Path::new(&root);
        if root.exists() || args.next().is_some() {
            return Err("expected a fresh probe directory".into());
        }
        let InstallOutcome::Installed(record) =
            package.install_approved(root).map_err(|e| e.to_string())?
        else {
            return Err("unexpected existing device".into());
        };
        activate_installed(root, &record)?;
        let id = hex_lattice_contract::DeviceTypeId::new(&record.type_id)
            .map_err(|_| "invalid type id")?;
        if let Some(Err(message)) =
            hex_devices::installed_presentation(id).and_then(|device| device.panel.as_ref())
        {
            return Err(format!("invalid device panel · {message}"));
        }
    }
    Ok(())
}
