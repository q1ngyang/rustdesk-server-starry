use sodiumoxide::crypto::sign;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

const PRIVATE: &str = "id_ed25519";
const PUBLIC: &str = "id_ed25519.pub";

fn create(name: &str, text: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(name)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

pub fn load() -> io::Result<(String, sign::SecretKey)> {
    // Both processes can start simultaneously on a shared data directory.
    #[cfg(unix)]
    let dir = fs::File::open(".")?;
    #[cfg(unix)]
    fs2::FileExt::lock_exclusive(&dir)?;
    let invalid = || {
        io::Error::new(io::ErrorKind::InvalidData,
        "incomplete or inconsistent identity. Restore both id_ed25519 files from the matching backup")
    };
    let present = |path: &str| match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(invalid()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    };
    match (present(PRIVATE)?, present(PUBLIC)?) {
        (true, true) => {
            let raw = base64::decode(fs::read_to_string(PRIVATE)?.trim()).map_err(|_| invalid())?;
            let sk = sign::SecretKey::from_slice(&raw).ok_or_else(invalid)?;
            let seed = sign::Seed::from_slice(&raw[..sign::SEEDBYTES]).ok_or_else(invalid)?;
            let (pk, expected) = sign::keypair_from_seed(&seed);
            let public = base64::encode(pk);
            if sk != expected || fs::read_to_string(PUBLIC)?.trim() != public {
                return Err(invalid());
            }
            Ok((public, sk))
        }
        (false, false) => {
            let db = std::env::var("DB_URL").unwrap_or_else(|_| "db_v2.sqlite3".into());
            for path in [
                &db,
                &format!("{db}-wal"),
                &format!("{db}-shm"),
                &format!("{db}-journal"),
            ] {
                if Path::new(path).try_exists()? {
                    return Err(invalid());
                }
            }
            for _ in 0..300 {
                let (pk, sk) = sign::gen_keypair();
                let public = base64::encode(pk);
                if public.contains('/') {
                    continue;
                }
                create(PRIVATE, &base64::encode(&sk))?;
                create(PUBLIC, &public)?;
                #[cfg(unix)]
                dir.sync_all()?;
                return Ok((public, sk));
            }
            Err(io::Error::other("cannot generate compatible public key"))
        }
        _ => Err(invalid()),
    }
}
