use alloc::vec::Vec;
use alloc::string::String;
use crate::ide::IdeDrive;
use crate::serial_println;

const SECTOR_SIZE: usize = 512;
const CLUSTER_SIZE: usize = 2048;
const SECTORS_PER_CLUSTER: u8 = 4;

const RESERVED_SECTORS: u16 = 1;
const NUM_FATS: u8 = 2;
const ROOT_ENTRIES: u16 = 512;
const SECTORS_PER_FAT: u16 = 32;
const TOTAL_SECTORS: u16 = 32768;

const FAT1_START: u64 = RESERVED_SECTORS as u64;
const FAT2_START: u64 = FAT1_START + SECTORS_PER_FAT as u64;
const ROOT_DIR_START: u64 = FAT2_START + SECTORS_PER_FAT as u64;
const ROOT_DIR_SECTORS: u16 = (ROOT_ENTRIES * 32) / SECTOR_SIZE as u16;
const DATA_START: u64 = ROOT_DIR_START + ROOT_DIR_SECTORS as u64;
const MAX_CLUSTERS: u16 = ((TOTAL_SECTORS as u32 - DATA_START as u32) / SECTORS_PER_CLUSTER as u32) as u16;

const FAT_EOC: u16 = 0xFFF8;
const FAT_FREE: u16 = 0x0000;
const FAT_BAD: u16 = 0xFFF7;

const CACHE_SIZE: usize = 32;

const ATTR_READ_ONLY: u8 = 0x01;
const ATTR_HIDDEN: u8 = 0x02;
const ATTR_SYSTEM: u8 = 0x04;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;

#[derive(Clone, Copy, Debug)]
pub struct DirEntry {
    pub name: [u8; 11],
    pub attr: u8,
    pub cluster: u16,
    pub size: u32,
    pub dir_cluster: u16,
    pub entry_index: u32,
}

impl DirEntry {
    pub fn is_dir(&self) -> bool { self.attr & ATTR_DIRECTORY != 0 }
    pub fn is_file(&self) -> bool { self.attr & ATTR_DIRECTORY == 0 }
    pub fn display_name(&self) -> String {
        let name = core::str::from_utf8(&self.name[..8]).unwrap_or("").trim_end();
        let ext = core::str::from_utf8(&self.name[8..11]).unwrap_or("").trim_end();
        if ext.is_empty() {
            String::from(name)
        } else {
            alloc::format!("{}.{}", name, ext)
        }
    }
}

struct Cache {
    tags: [i64; CACHE_SIZE],
    data: [[u8; SECTOR_SIZE]; CACHE_SIZE],
    dirty: [bool; CACHE_SIZE],
}

impl Cache {
    fn new() -> Self {
        Cache {
            tags: [-1i64; CACHE_SIZE],
            data: [[0u8; SECTOR_SIZE]; CACHE_SIZE],
            dirty: [false; CACHE_SIZE],
        }
    }

    fn read_sector(&mut self, lba: u64, drive: &mut IdeDrive) -> Option<&mut [u8; SECTOR_SIZE]> {
        let idx = (lba as usize) % CACHE_SIZE;
        if self.tags[idx] == lba as i64 {
            return Some(&mut self.data[idx]);
        }
        if self.dirty[idx] {
            let old_lba = self.tags[idx] as u64;
            drive.write_sectors(old_lba, 1, &self.data[idx]);
            self.dirty[idx] = false;
        }
        let mut buf = [0u8; SECTOR_SIZE];
        if !drive.read_sectors(lba, 1, &mut buf) {
            return None;
        }
        self.tags[idx] = lba as i64;
        self.data[idx] = buf;
        Some(&mut self.data[idx])
    }

    fn write_sector(&mut self, lba: u64, data: &[u8], drive: &mut IdeDrive) -> bool {
        let idx = (lba as usize) % CACHE_SIZE;
        if self.dirty[idx] && self.tags[idx] >= 0 && self.tags[idx] as u64 != lba {
            let old_lba = self.tags[idx] as u64;
            drive.write_sectors(old_lba, 1, &self.data[idx]);
        }
        self.data[idx][..data.len().min(SECTOR_SIZE)].copy_from_slice(&data[..data.len().min(SECTOR_SIZE)]);
        self.tags[idx] = lba as i64;
        self.dirty[idx] = false;
        drive.write_sectors(lba, 1, &self.data[idx])
    }

    fn mark_dirty(&mut self, lba: u64) {
        let idx = (lba as usize) % CACHE_SIZE;
        if self.tags[idx] == lba as i64 {
            self.dirty[idx] = true;
        }
    }

    fn flush(&mut self, drive: &mut IdeDrive) {
        for i in 0..CACHE_SIZE {
            if self.dirty[i] && self.tags[i] >= 0 {
                drive.write_sectors(self.tags[i] as u64, 1, &self.data[i]);
                self.dirty[i] = false;
            }
        }
    }
}

pub struct Fat16 {
    drive: IdeDrive,
    cache: Cache,
    fat: Vec<u8>,
    cwd_cluster: u16,
    cwd_path: Vec<String>,
}

fn cluster_to_lba(cluster: u16) -> u64 {
    DATA_START + (cluster as u64 - 2) * SECTORS_PER_CLUSTER as u64
}

fn fat_offset(cluster: u16) -> usize {
    cluster as usize * 2
}

impl Fat16 {
    fn new(drive: IdeDrive) -> Self {
        Fat16 {
            drive,
            cache: Cache::new(),
            fat: alloc::vec![0u8; SECTORS_PER_FAT as usize * SECTOR_SIZE],
            cwd_cluster: 0,
            cwd_path: Vec::new(),
        }
    }

    fn read_fat_entry(&self, cluster: u16) -> u16 {
        let off = fat_offset(cluster);
        if off + 1 < self.fat.len() {
            (self.fat[off] as u16) | ((self.fat[off + 1] as u16) << 8)
        } else {
            FAT_EOC
        }
    }

    fn write_fat_entry(&mut self, cluster: u16, value: u16) {
        let off = fat_offset(cluster);
        if off + 1 < self.fat.len() {
            self.fat[off] = value as u8;
            self.fat[off + 1] = (value >> 8) as u8;
        }
    }

    fn alloc_cluster(&mut self) -> Option<u16> {
        for c in 2..MAX_CLUSTERS + 2 {
            if self.read_fat_entry(c) == FAT_FREE {
                self.write_fat_entry(c, FAT_EOC);
                let lba = cluster_to_lba(c);
                let zeros = [0u8; SECTOR_SIZE];
                for s in 0..SECTORS_PER_CLUSTER {
                    self.cache.write_sector(lba + s as u64, &zeros, &mut self.drive);
                }
                return Some(c);
            }
        }
        None
    }

    fn free_cluster_chain(&mut self, start: u16) {
        let mut c = start;
        while c >= 2 && c < FAT_EOC && c != FAT_BAD {
            let next = self.read_fat_entry(c);
            self.write_fat_entry(c, FAT_FREE);
            c = next;
        }
    }

    fn load_fat(&mut self) -> bool {
        let fat_sectors = SECTORS_PER_FAT as u16;
        for i in 0..fat_sectors {
            let lba = FAT1_START + i as u64;
            let off = i as usize * SECTOR_SIZE;
            let sector = match self.cache.read_sector(lba, &mut self.drive) {
                Some(s) => s,
                None => return false,
            };
            self.fat[off..off + SECTOR_SIZE].copy_from_slice(sector);
        }
        true
    }

    fn flush_fat(&mut self) {
        let fat_sectors = SECTORS_PER_FAT as u16;
        for i in 0..fat_sectors {
            let lba1 = FAT1_START + i as u64;
            let lba2 = FAT2_START + i as u64;
            let off = i as usize * SECTOR_SIZE;
            self.cache.write_sector(lba1, &self.fat[off..off + SECTOR_SIZE], &mut self.drive);
            self.cache.write_sector(lba2, &self.fat[off..off + SECTOR_SIZE], &mut self.drive);
        }
    }

    fn read_dir_entries(&mut self, cluster: u16) -> Vec<(DirEntry, u32)> {
        let mut entries = Vec::new();
        let mut idx: u32 = 0;

        if cluster == 0 {
            for s in 0..ROOT_DIR_SECTORS {
                let lba = ROOT_DIR_START + s as u64;
                let sector = match self.cache.read_sector(lba, &mut self.drive) {
                    Some(sec) => *sec,
                    None => break,
                };
                for i in (0..SECTOR_SIZE).step_by(32) {
                    let raw = &sector[i..i + 32];
                    if raw[0] == 0x00 {
                        return entries;
                    }
                    if raw[0] == 0xE5 {
                        idx += 1;
                        continue;
                    }
                    if raw[0] == 0x05 || raw[11] == 0x0F {
                        idx += 1;
                        continue;
                    }
                    if let Some(entry) = parse_dir_entry(raw, 0, idx) {
                        entries.push((entry, idx));
                    }
                    idx += 1;
                }
            }
        } else {
            let mut c = cluster;
            while c >= 2 && c < FAT_EOC && c != FAT_BAD {
                let lba = cluster_to_lba(c);
                for s in 0..SECTORS_PER_CLUSTER {
                    let sector = match self.cache.read_sector(lba + s as u64, &mut self.drive) {
                        Some(sec) => *sec,
                        None => break,
                    };
                    for i in (0..SECTOR_SIZE).step_by(32) {
                        let raw = &sector[i..i + 32];
                        if raw[0] == 0x00 {
                            return entries;
                        }
                        if raw[0] == 0xE5 || raw[11] == 0x0F {
                            idx += 1;
                            continue;
                        }
                        if let Some(entry) = parse_dir_entry(raw, c, idx) {
                            entries.push((entry, idx));
                        }
                        idx += 1;
                    }
                }
                c = self.read_fat_entry(c);
            }
        }
        entries
    }

    fn resolve_path(&mut self, path: &str) -> (u16, String) {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return (0, String::new());
        }
        let mut dir_cluster = self.cwd_cluster;
        if path.starts_with('/') {
            dir_cluster = 0;
        }
        for i in 0..parts.len() - 1 {
            let name = parts[i];
            let entries = self.read_dir_entries(dir_cluster);
            let mut found = false;
            for (e, _) in &entries {
                if matches_name(e, name) && e.is_dir() {
                    dir_cluster = e.cluster;
                    found = true;
                    break;
                }
            }
            if !found {
                return (u16::MAX, String::new());
            }
        }
        (dir_cluster, String::from(parts[parts.len() - 1]))
    }

    fn find_entry_in_dir(&mut self, dir_cluster: u16, name: &str) -> Option<DirEntry> {
        let entries = self.read_dir_entries(dir_cluster);
        for (e, _) in entries {
            if matches_name(&e, name) {
                return Some(e);
            }
        }
        None
    }

    fn write_dir_entry(&mut self, dir_cluster: u16, entry: &DirEntry) -> bool {
        let mut sector_lbas = Vec::new();

        if dir_cluster == 0 {
            for s in 0..ROOT_DIR_SECTORS {
                sector_lbas.push(ROOT_DIR_START + s as u64);
            }
        } else {
            let mut c = dir_cluster;
            while c >= 2 && c < FAT_EOC && c != FAT_BAD {
                let lba = cluster_to_lba(c);
                for s in 0..SECTORS_PER_CLUSTER {
                    sector_lbas.push(lba + s as u64);
                }
                c = self.read_fat_entry(c);
            }
        }

        for lba in sector_lbas {
            let sector = match self.cache.read_sector(lba, &mut self.drive) {
                Some(s) => *s,
                None => continue,
            };
            for i in (0..SECTOR_SIZE).step_by(32) {
                if sector[i] == 0x00 || sector[i] == 0xE5 {
                    let mut raw = [0u8; 32];
                    raw[0..11].copy_from_slice(&entry.name);
                    raw[11] = entry.attr;
                    raw[20] = 0;
                    raw[21] = 0;
                    raw[26] = (entry.cluster & 0xFF) as u8;
                    raw[27] = (entry.cluster >> 8) as u8;
                    raw[28] = (entry.size & 0xFF) as u8;
                    raw[29] = ((entry.size >> 8) & 0xFF) as u8;
                    raw[30] = ((entry.size >> 16) & 0xFF) as u8;
                    raw[31] = ((entry.size >> 24) & 0xFF) as u8;
                    let sector_ref = self.cache.read_sector(lba, &mut self.drive).unwrap();
                    sector_ref[i..i + 32].copy_from_slice(&raw);
                    self.cache.mark_dirty(lba);
                    return true;
                }
            }
        }
        false
    }

    fn remove_dir_entry(&mut self, dir_cluster: u16, name: &str) -> bool {
        let mut sector_lbas = Vec::new();

        if dir_cluster == 0 {
            for s in 0..ROOT_DIR_SECTORS {
                sector_lbas.push(ROOT_DIR_START + s as u64);
            }
        } else {
            let mut c = dir_cluster;
            while c >= 2 && c < FAT_EOC && c != FAT_BAD {
                let lba = cluster_to_lba(c);
                for s in 0..SECTORS_PER_CLUSTER {
                    sector_lbas.push(lba + s as u64);
                }
                c = self.read_fat_entry(c);
            }
        }

        for lba in sector_lbas {
            let sector = match self.cache.read_sector(lba, &mut self.drive) {
                Some(s) => *s,
                None => continue,
            };
            for i in (0..SECTOR_SIZE).step_by(32) {
                if sector[i] == 0x00 {
                    return false;
                }
                if sector[i] == 0xE5 {
                    continue;
                }
                let mut entry_name = [0u8; 11];
                entry_name.copy_from_slice(&sector[i..i + 11]);
                if matches_83(&entry_name, name) {
                    let sector_ref = self.cache.read_sector(lba, &mut self.drive).unwrap();
                    sector_ref[i] = 0xE5;
                    self.cache.mark_dirty(lba);
                    return true;
                }
            }
        }
        false
    }

    fn read_cluster_chain(&mut self, start_cluster: u16, buf: &mut [u8]) -> usize {
        let mut c = start_cluster;
        let mut offset = 0;
        while c >= 2 && c < FAT_EOC && c != FAT_BAD && offset < buf.len() {
            let lba = cluster_to_lba(c);
            for s in 0..SECTORS_PER_CLUSTER {
                if offset >= buf.len() {
                    break;
                }
                let sector = match self.cache.read_sector(lba + s as u64, &mut self.drive) {
                    Some(sec) => *sec,
                    None => break,
                };
                let copy = (SECTOR_SIZE).min(buf.len() - offset);
                buf[offset..offset + copy].copy_from_slice(&sector[..copy]);
                offset += copy;
            }
            c = self.read_fat_entry(c);
        }
        offset
    }

    fn write_cluster_chain(&mut self, start_cluster: u16, data: &[u8]) -> u16 {
        if data.is_empty() {
            return start_cluster;
        }

        let mut current = start_cluster;
        let mut offset = 0;
        let mut first = start_cluster;

        if start_cluster < 2 {
            match self.alloc_cluster() {
                Some(c) => {
                    first = c;
                    current = c;
                }
                None => return 0,
            }
        }

        let mut _prev = 0u16;

        while offset < data.len() {
            let lba = cluster_to_lba(current);
            for s in 0..SECTORS_PER_CLUSTER {
                if offset >= data.len() {
                    break;
                }
                let copy = SECTOR_SIZE.min(data.len() - offset);
                let mut buf = [0u8; SECTOR_SIZE];
                buf[..copy].copy_from_slice(&data[offset..offset + copy]);
                self.cache.write_sector(lba + s as u64, &buf, &mut self.drive);
                offset += copy;
            }
            let next = self.read_fat_entry(current);
            if next >= FAT_EOC || next == FAT_BAD {
                if offset < data.len() {
                    match self.alloc_cluster() {
                        Some(nc) => {
                            self.write_fat_entry(current, nc);
                            _prev = current;
                            current = nc;
                        }
                        None => break,
                    }
                } else {
                    break;
                }
            } else {
                _prev = current;
                current = next;
            }
        }

        first
    }

    pub fn list_dir(&mut self, path: &str) -> Vec<DirEntry> {
        if path.is_empty() {
            let entries = self.read_dir_entries(self.cwd_cluster);
            return entries.into_iter().map(|(e, _)| e).collect();
        }
        
        let (dir_cluster, filename) = self.resolve_path(path);
        if dir_cluster == u16::MAX {
            return Vec::new();
        }
        
        // filename is the target directory
        let target_cluster = if filename.is_empty() {
            dir_cluster
        } else {
            match self.find_entry_in_dir(dir_cluster, &filename) {
                Some(e) if e.is_dir() => e.cluster,
                _ => return Vec::new(),
            }
        };

        let entries = self.read_dir_entries(target_cluster);
        entries.into_iter().map(|(e, _)| e).collect()
    }

    pub fn read_file(&mut self, path: &str) -> Option<Vec<u8>> {
        let (dir_cluster, filename) = self.resolve_path(path);
        if dir_cluster == u16::MAX || filename.is_empty() {
            return None;
        }
        let entry = self.find_entry_in_dir(dir_cluster, &filename)?;
        if !entry.is_file() {
            return None;
        }
        let mut buf = alloc::vec![0u8; entry.size as usize];
        let read = self.read_cluster_chain(entry.cluster, &mut buf);
        buf.truncate(read);
        Some(buf)
    }

    pub fn write_file(&mut self, path: &str, data: &[u8]) -> bool {
        let (dir_cluster, filename) = self.resolve_path(path);
        if dir_cluster == u16::MAX || filename.is_empty() {
            return false;
        }

        let existing = self.find_entry_in_dir(dir_cluster, &filename);
        if let Some(entry) = existing {
            if entry.cluster >= 2 {
                self.free_cluster_chain(entry.cluster);
            }
            self.remove_dir_entry(dir_cluster, &filename);
        }

        let cluster = if data.is_empty() {
            match self.alloc_cluster() {
                Some(c) => c,
                None => return false,
            }
        } else {
            let c = self.alloc_cluster();
            match c {
                Some(first) => {
                    self.write_fat_entry(first, FAT_EOC);
                    self.write_cluster_chain(first, data)
                }
                None => return false,
            }
        };

        let mut name83 = [b' '; 11];
        fill_83_name(&mut name83, &filename);

        let entry = DirEntry {
            name: name83,
            attr: ATTR_ARCHIVE,
            cluster,
            size: data.len() as u32,
            dir_cluster,
            entry_index: 0,
        };

        let ok = self.write_dir_entry(dir_cluster, &entry);
        if ok {
            self.flush_fat();
        }
        ok
    }

    pub fn delete_file(&mut self, path: &str) -> bool {
        let (dir_cluster, filename) = self.resolve_path(path);
        if dir_cluster == u16::MAX || filename.is_empty() {
            return false;
        }
        let entry = match self.find_entry_in_dir(dir_cluster, &filename) {
            Some(e) => e,
            None => return false,
        };
        if entry.is_dir() {
            return false;
        }
        if entry.cluster >= 2 {
            self.free_cluster_chain(entry.cluster);
        }
        let ok = self.remove_dir_entry(dir_cluster, &filename);
        if ok {
            self.flush_fat();
        }
        ok
    }

    pub fn mkdir(&mut self, path: &str) -> bool {
        let (parent_cluster, dirname) = self.resolve_path(path);
        if parent_cluster == u16::MAX || dirname.is_empty() {
            return false;
        }

        if self.find_entry_in_dir(parent_cluster, &dirname).is_some() {
            return false;
        }

        let cluster = match self.alloc_cluster() {
            Some(c) => c,
            None => return false,
        };

        let lba = cluster_to_lba(cluster);
        let dot_raw = make_dotdot_entry(".", cluster);
        let dotdot_raw = make_dotdot_entry("..", parent_cluster);
        let sector = self.cache.read_sector(lba, &mut self.drive).unwrap();
        sector[0..32].copy_from_slice(&dot_raw);
        sector[32..64].copy_from_slice(&dotdot_raw);
        self.cache.mark_dirty(lba);

        let mut name83 = [b' '; 11];
        fill_83_name(&mut name83, &dirname);

        let entry = DirEntry {
            name: name83,
            attr: ATTR_DIRECTORY,
            cluster,
            size: 0,
            dir_cluster: parent_cluster,
            entry_index: 0,
        };

        let ok = self.write_dir_entry(parent_cluster, &entry);
        if ok {
            self.flush_fat();
        }
        ok
    }

    pub fn rmdir(&mut self, path: &str) -> bool {
        let (parent_cluster, dirname) = self.resolve_path(path);
        if parent_cluster == u16::MAX || dirname.is_empty() {
            return false;
        }
        let entry = match self.find_entry_in_dir(parent_cluster, &dirname) {
            Some(e) => e,
            None => return false,
        };
        if !entry.is_dir() {
            return false;
        }

        let children = self.read_dir_entries(entry.cluster);
        let real_children: Vec<_> = children.into_iter()
            .filter(|(e, _)| {
                let n = core::str::from_utf8(&e.name[..8]).unwrap_or("").trim_end();
                let ext = core::str::from_utf8(&e.name[8..11]).unwrap_or("").trim_end();
                let full = if ext.is_empty() { String::from(n) } else { alloc::format!("{}.{}", n, ext) };
                full != "." && full != ".."
            })
            .collect();
        if !real_children.is_empty() {
            return false;
        }

        if entry.cluster >= 2 {
            self.free_cluster_chain(entry.cluster);
        }
        let ok = self.remove_dir_entry(parent_cluster, &dirname);
        if ok {
            self.flush_fat();
        }
        ok
    }

    pub fn cd(&mut self, path: &str) -> bool {
        if path == "/" || path.is_empty() {
            self.cwd_cluster = 0;
            self.cwd_path.clear();
            return true;
        }
        if path == ".." {
            if !self.cwd_path.is_empty() {
                self.cwd_path.pop();
                self.cwd_cluster = self.resolve_cwd();
            } else {
                self.cwd_cluster = 0;
            }
            return true;
        }
        if path == "." {
            return true;
        }

        let abs_path = if path.starts_with('/') {
            String::from(path)
        } else {
            let mut p = self.pwd();
            p.push_str(path);
            p
        };

        let (cluster, name) = self.resolve_path(&abs_path);
        if cluster == u16::MAX || name.is_empty() {
            return false;
        }

        let entry = match self.find_entry_in_dir(cluster, &name) {
            Some(e) => e,
            None => return false,
        };
        if !entry.is_dir() {
            return false;
        }

        self.cwd_cluster = entry.cluster;
        self.cwd_path.clear();
        let parts: Vec<&str> = abs_path.split('/').filter(|p| !p.is_empty()).collect();
        for p in parts {
            self.cwd_path.push(String::from(p));
        }
        true
    }

    fn resolve_cwd(&mut self) -> u16 {
        if self.cwd_path.is_empty() {
            return 0;
        }
        let path = self.cwd_path.clone();
        let mut cluster = 0u16;
        for part in &path {
            match self.find_entry_in_dir(cluster, part) {
                Some(e) if e.is_dir() => cluster = e.cluster,
                _ => return 0,
            }
        }
        cluster
    }

    pub fn pwd(&self) -> String {
        if self.cwd_path.is_empty() {
            return String::from("/");
        }
        let mut s = String::new();
        for p in &self.cwd_path {
            s.push('/');
            s.push_str(p);
        }
        s.push('/');
        s
    }

    pub fn sync(&mut self) {
        self.flush_fat();
        self.cache.flush(&mut self.drive);
    }
}

pub fn format(drive: &mut IdeDrive) -> bool {
    serial_println!("[FAT16] formatting...");

    let mut boot = [0u8; SECTOR_SIZE];
    boot[0] = 0xEB; boot[1] = 0x3C; boot[2] = 0x90;
    boot[3..11].copy_from_slice(b"minBare ");
    boot[11] = (SECTOR_SIZE & 0xFF) as u8;
    boot[12] = ((SECTOR_SIZE >> 8) & 0xFF) as u8;
    boot[13] = SECTORS_PER_CLUSTER;
    boot[14] = (RESERVED_SECTORS & 0xFF) as u8;
    boot[15] = ((RESERVED_SECTORS >> 8) & 0xFF) as u8;
    boot[16] = NUM_FATS;
    boot[17] = (ROOT_ENTRIES & 0xFF) as u8;
    boot[18] = ((ROOT_ENTRIES >> 8) & 0xFF) as u8;
    boot[19] = (TOTAL_SECTORS & 0xFF) as u8;
    boot[20] = ((TOTAL_SECTORS >> 8) & 0xFF) as u8;
    boot[21] = 0xF8;
    boot[22] = (SECTORS_PER_FAT & 0xFF) as u8;
    boot[23] = ((SECTORS_PER_FAT >> 8) & 0xFF) as u8;
    boot[24] = 63; boot[25] = 0;
    boot[26] = 16; boot[27] = 0;
    boot[28..32].copy_from_slice(&[0, 0, 0, 0]);
    boot[36] = 0x80;
    boot[38] = 0x29;
    boot[39..43].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    boot[43..54].copy_from_slice(b"NO NAME    ");
    boot[54..62].copy_from_slice(b"FAT16   ");
    boot[510] = 0x55;
    boot[511] = 0xAA;
    if !drive.write_sectors(0, 1, &boot) {
        serial_println!("[FAT16] write boot sector failed");
        return false;
    }

    let mut fat_sector = [0u8; SECTOR_SIZE];
    fat_sector[0] = 0xF8; fat_sector[1] = 0xFF;
    fat_sector[2] = 0xFF; fat_sector[3] = 0xFF;
    for i in 0..SECTORS_PER_FAT {
        let lba = FAT1_START + i as u64;
        let data = if i == 0 { &fat_sector[..] } else { &[0u8; SECTOR_SIZE][..] };
        if !drive.write_sectors(lba, 1, data) {
            serial_println!("[FAT16] write FAT1 sector {} failed", i);
            return false;
        }
        let lba2 = FAT2_START + i as u64;
        if !drive.write_sectors(lba2, 1, data) {
            serial_println!("[FAT16] write FAT2 sector {} failed", i);
            return false;
        }
    }

    let zeros = [0u8; SECTOR_SIZE];
    for i in 0..ROOT_DIR_SECTORS {
        let lba = ROOT_DIR_START + i as u64;
        if !drive.write_sectors(lba, 1, &zeros) {
            serial_println!("[FAT16] write root dir sector {} failed", i);
            return false;
        }
    }

    serial_println!("[OK] FAT16 formatted");
    true
}

pub fn mount(drive: IdeDrive) -> Option<Fat16> {
    let mut fs = Fat16::new(drive);
    if !fs.load_fat() {
        serial_println!("[FAT16] load FAT failed");
        return None;
    }
    serial_println!("[OK] FAT16 mounted");
    Some(fs)
}

fn parse_dir_entry(raw: &[u8], dir_cluster: u16, idx: u32) -> Option<DirEntry> {
    if raw[0] == 0x00 || raw[0] == 0xE5 {
        return None;
    }
    let mut name = [0u8; 11];
    name.copy_from_slice(&raw[0..11]);
    let attr = raw[11];
    let cluster = ((raw[27] as u16) << 8) | (raw[26] as u16);
    let size = (raw[28] as u32)
        | ((raw[29] as u32) << 8)
        | ((raw[30] as u32) << 16)
        | ((raw[31] as u32) << 24);
    Some(DirEntry { name, attr, cluster, size, dir_cluster, entry_index: idx })
}

fn matches_name(entry: &DirEntry, name: &str) -> bool {
    matches_83(&entry.name, name)
}

fn matches_83(name83: &[u8; 11], name: &str) -> bool {
    let (base, ext) = split_83(name);
    let mut expected = [b' '; 11];
    for (i, c) in base.bytes().enumerate().take(8) {
        expected[i] = c.to_ascii_uppercase();
    }
    for (i, c) in ext.bytes().enumerate().take(3) {
        expected[8 + i] = c.to_ascii_uppercase();
    }
    expected == *name83
}

fn split_83(name: &str) -> (&str, &str) {
    match name.find('.') {
        Some(i) => (&name[..i], &name[i + 1..]),
        None => (name, ""),
    }
}

fn fill_83_name(dest: &mut [u8; 11], name: &str) {
    let (base, ext) = split_83(name);
    for c in dest.iter_mut() { *c = b' '; }
    for (i, c) in base.bytes().enumerate().take(8) {
        dest[i] = c.to_ascii_uppercase();
    }
    for (i, c) in ext.bytes().enumerate().take(3) {
        dest[8 + i] = c.to_ascii_uppercase();
    }
}

fn make_dotdot_entry(name: &str, cluster: u16) -> [u8; 32] {
    let mut raw = [0u8; 32];
    if name == "." {
        raw[0] = b'.';
        for i in 1..11 { raw[i] = b' '; }
    } else {
        raw[0] = b'.'; raw[1] = b'.';
        for i in 2..11 { raw[i] = b' '; }
    }
    raw[11] = ATTR_DIRECTORY;
    raw[26] = (cluster & 0xFF) as u8;
    raw[27] = (cluster >> 8) as u8;
    raw
}
