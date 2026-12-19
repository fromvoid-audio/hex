//! CPAL backends offered by hex. Only the OS backend supplies defaults.
//! Explicit selections retain their host even when device names coincide.

pub(crate) fn asio() -> Option<cpal::Host> {
    #[cfg(all(windows, feature = "asio"))]
    return cpal::host_from_id(cpal::HostId::Asio).ok();
    #[cfg(not(all(windows, feature = "asio")))]
    None
}

pub(crate) fn selected(id: cpal::HostId) -> Option<cpal::Host> {
    let default = cpal::default_host();
    if default.id() == id {
        Some(default)
    } else {
        asio().filter(|host| host.id() == id)
    }
}

pub(crate) fn label(host: cpal::HostId, name: String) -> String {
    if cfg!(all(windows, feature = "asio")) {
        format!("{host} · {name}")
    } else {
        name
    }
}
