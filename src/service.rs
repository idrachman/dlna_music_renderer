//! Whether the renderer runs as a systemd service on Linux.
//!
//! systemd puts every service in a control group named after its unit, such
//! as `/system.slice/dlna-music-renderer.service`. A renderer started by hand
//! from a terminal, an SSH login or a desktop session sits in a `.scope`
//! group instead, so the group's last name tells the two apart. This is
//! sturdier than checking `INVOCATION_ID`, which child processes inherit.

/// The systemd service the renderer runs as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemdService {
    /// The unit name, e.g. `dlna-music-renderer.service`.
    pub unit: String,
    /// A user service (`systemctl --user`) rather than a system service.
    pub user: bool,
}

impl SystemdService {
    /// The command that stops the service.
    pub fn stop_command(&self) -> String {
        if self.user {
            format!("systemctl --user stop {}", self.unit)
        } else {
            format!("sudo systemctl stop {}", self.unit)
        }
    }
}

/// The systemd service this process runs as, if any. Always `None` outside
/// Linux.
pub fn systemd_service() -> Option<SystemdService> {
    #[cfg(target_os = "linux")]
    {
        let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        service_from_cgroup(&cgroup)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Reads the unit from the text of `/proc/<pid>/cgroup`: the unified
/// hierarchy's `0::<path>` line, or on older systems with the legacy
/// hierarchy, the `name=systemd` line.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn service_from_cgroup(cgroup: &str) -> Option<SystemdService> {
    let path = cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .or_else(|| {
            cgroup.lines().find_map(|line| {
                let mut fields = line.splitn(3, ':');
                let (_, controllers, path) = (fields.next()?, fields.next()?, fields.next()?);
                (controllers == "name=systemd").then_some(path)
            })
        })?;

    let unit = path.trim().rsplit('/').next()?;
    if !unit.ends_with(".service") || unit.len() == ".service".len() {
        return None;
    }
    // User services live under the user's manager, user@<uid>.service.
    let user = path
        .split('/')
        .any(|part| part.starts_with("user@") && part.ends_with(".service"));
    Some(SystemdService {
        unit: unit.to_owned(),
        user,
    })
}

#[cfg(test)]
mod tests {
    use super::{SystemdService, service_from_cgroup};

    fn service(unit: &str, user: bool) -> Option<SystemdService> {
        Some(SystemdService {
            unit: unit.to_owned(),
            user,
        })
    }

    #[test]
    fn system_service_is_detected() {
        assert_eq!(
            service_from_cgroup("0::/system.slice/dlna-music-renderer.service\n"),
            service("dlna-music-renderer.service", false)
        );
    }

    #[test]
    fn user_service_is_detected() {
        assert_eq!(
            service_from_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/dlna_music_renderer.service\n"
            ),
            service("dlna_music_renderer.service", true)
        );
    }

    #[test]
    fn legacy_hierarchy_uses_the_systemd_line() {
        let cgroup = "12:memory:/system.slice/dlna-music-renderer.service\n\
                      1:name=systemd:/system.slice/dlna-music-renderer.service\n";
        assert_eq!(
            service_from_cgroup(cgroup),
            service("dlna-music-renderer.service", false)
        );
    }

    #[test]
    fn started_by_hand_is_not_a_service() {
        for cgroup in [
            // SSH or console login.
            "0::/user.slice/user-1000.slice/session-3.scope\n",
            // A terminal in a desktop session, under the user's manager.
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.gnome.Terminal.slice/vte-spawn-1c2d.scope\n",
            // A container with its own cgroup namespace.
            "0::/\n",
            "",
        ] {
            assert_eq!(service_from_cgroup(cgroup), None, "{cgroup:?}");
        }
    }
}
