use super::*;
use flate2::{Compression, write::GzEncoder};
use tar::{Builder as Tar, EntryType, Header};
use zip::{ZipWriter, write::SimpleFileOptions};

fn tarball(entries: &[(&str, EntryType, &[u8])]) -> File {
    let mut builder = Tar::new(GzEncoder::new(
        tempfile::tempfile().unwrap(),
        Compression::fast(),
    ));
    for &(name, ty, contents) in entries {
        let mut header = Header::new_ustar();
        header.set_entry_type(ty);
        header.set_mode(0o755);
        header.set_size(contents.len() as u64);
        if ty.is_symlink() || ty.is_hard_link() {
            header.set_link_name("outside").unwrap();
        }
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        builder.append(&header, contents).unwrap();
    }
    let mut file = builder.into_inner().unwrap().finish().unwrap();
    file.rewind().unwrap();
    file
}

fn extract_tar(mut file: File, dir: &Path, names: &[&str]) -> Result<()> {
    let mut unpack = Unpack {
        dir,
        names,
        total: 0,
        files: Files::new(),
    };
    untar(&mut file, &mut unpack)?;
    ensure!(unpack.files.len() == names.len(), "incomplete bundle");
    Ok(())
}

#[test]
fn gzip_tar_accepts_only_complete_distinct_root_regular_files() {
    let root = tempfile::tempdir().unwrap();
    let names = &["astynomux", "astynomux-cli", "astynomux-core"];
    let valid: Vec<_> = names
        .iter()
        .map(|&n| (n, EntryType::Regular, n.as_bytes()))
        .collect();
    extract_tar(tarball(&valid), root.path(), names).unwrap();
    assert_eq!(
        std::fs::read(root.path().join(names[2])).unwrap(),
        b"astynomux-core"
    );
    for entries in [
        vec![("../escaped", EntryType::Regular, &b"x"[..])],
        vec![("astynomux", EntryType::Symlink, &b""[..])],
        vec![("astynomux", EntryType::Link, &b""[..])],
        vec![
            ("astynomux", EntryType::Regular, &b"x"[..]),
            ("astynomux", EntryType::Regular, &b"y"[..]),
        ],
        vec![("astynomux", EntryType::Regular, &b"x"[..])],
    ] {
        let dir = tempfile::tempdir_in(root.path()).unwrap();
        assert!(extract_tar(tarball(&entries), dir.path(), names).is_err());
    }
    assert!(!root.path().join("escaped").exists());
}

fn zipfile(name: &str, link: bool) -> File {
    let mut zip = ZipWriter::new(tempfile::tempfile().unwrap());
    if link {
        zip.add_symlink(name, "outside.exe", SimpleFileOptions::default())
            .unwrap();
    } else {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(b"payload").unwrap();
    }
    zip.finish().unwrap()
}

#[test]
fn zip_rejects_links_paths_and_fake_entry_counts_before_extraction() {
    let parent = tempfile::tempdir().unwrap();
    for (name, link, ok) in [
        ("app.exe", false, true),
        ("app.exe", true, false),
        ("../app.exe", false, false),
        ("dir/app.exe", false, false),
    ] {
        let dir = tempfile::tempdir_in(parent.path()).unwrap();
        let mut unpack = Unpack {
            dir: dir.path(),
            names: &["app.exe"],
            total: 0,
            files: Files::new(),
        };
        assert_eq!(unzip(&mut zipfile(name, link), &mut unpack).is_ok(), ok);
        if ok {
            assert_eq!(
                std::fs::read(dir.path().join("app.exe")).unwrap(),
                b"payload"
            );
        }
    }
    assert!(!parent.path().join("app.exe").exists());
    let mut file = zipfile("app.exe", false);
    file.seek(SeekFrom::End(-14)).unwrap();
    file.write_all(&[0xff; 4]).unwrap();
    let dir = tempfile::tempdir_in(parent.path()).unwrap();
    let mut unpack = Unpack {
        dir: dir.path(),
        names: &["app.exe"],
        total: 0,
        files: Files::new(),
    };
    assert!(unzip(&mut file, &mut unpack).is_err());
    assert!(!dir.path().join("app.exe").exists());
    let mut file = zipfile("app.exe", false);
    file.seek(SeekFrom::Start(30)).unwrap();
    file.write_all(b"../evil").unwrap();
    assert!(unzip(&mut file, &mut unpack).is_err());
    assert!(!dir.path().join("app.exe").exists());
}
