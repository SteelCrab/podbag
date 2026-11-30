//! Container checkpoints with CRIU, for `podbag cri`: the CRIU RPC messages, the archive in
//! CRI-O's layout, the dump of a running container and its restore into a new one.

pub mod archive;
#[cfg(target_os = "linux")]
pub mod criu;
#[cfg(target_os = "linux")]
pub mod dump;
pub mod mounts;
pub mod restore;
#[allow(missing_docs)]
pub mod rpc;

#[cfg(test)]
mod tests {
    use super::rpc::{CriuOpts, CriuReq, CriuReqType};
    use prost::Message;

    #[test]
    fn a_version_request_is_two_bytes() {
        let req = CriuReq {
            r#type: CriuReqType::Version as i32,
            ..Default::default()
        };
        assert_eq!(req.encode_to_vec(), vec![0x08, 0x0a]);
    }

    #[test]
    fn options_keep_criu_defaults() {
        assert_eq!(CriuOpts::default().images_dir_fd, -1);
        assert_eq!(CriuOpts::default().log_level(), 2);
    }
}
