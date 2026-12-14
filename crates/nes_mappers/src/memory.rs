//! Host-owned cartridge and NSF memory regions.

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct CartridgeMemory {
    pub prg_rom: Vec<u8>,
    pub chr_rom: Vec<u8>,
    pub prg_ram: Vec<u8>,
    pub chr_ram: Vec<u8>,
    pub nametable_ram: Vec<u8>,
}

impl CartridgeMemory {
    pub fn new(prg_rom: Vec<u8>, chr_rom: Vec<u8>, chr_ram_size: usize) -> Self {
        Self {
            prg_rom,
            chr_rom,
            prg_ram: vec![0; 0x2000],
            chr_ram: vec![0; chr_ram_size],
            nametable_ram: vec![0; 0x1000],
        }
    }

    pub fn with_prg_ram(mut self, size: usize) -> Self {
        self.prg_ram.resize(size, 0);
        self
    }

    /// Lay out an unbanked NSF image in CPU address space, including its lower RAM area.
    pub fn nsf_non_banked(image: &[u8], load_address: u16) -> Option<Self> {
        if load_address < 0x6000 {
            return None;
        }
        let start = usize::from(load_address - 0x6000);
        if start.checked_add(image.len())? > 0xa000 {
            return None;
        }
        let mut memory = Self::new(vec![0; 0x8000], Vec::new(), 0x2000);
        let lower = image.len().min(0x2000usize.saturating_sub(start));
        if lower != 0 {
            memory.prg_ram[start..start + lower].copy_from_slice(&image[..lower]);
        }
        let upper_start = start.saturating_sub(0x2000);
        memory.prg_rom[upper_start..upper_start + image.len() - lower]
            .copy_from_slice(&image[lower..]);
        Some(memory)
    }

    /// Build shared writable bank backing for an FDS NSF image in `prg_ram`.
    pub fn nsf_fds_banked(image: &[u8], load_address: u16) -> Option<Self> {
        if load_address < 0x6000 {
            return None;
        }
        let offset = usize::from(load_address & 0x0fff);
        let len = offset.checked_add(image.len())?;
        if len > 0x100000 {
            return None;
        }
        let mut memory = Self::new(Vec::new(), Vec::new(), 0x2000);
        memory.prg_ram = vec![0; len.div_ceil(0x1000) * 0x1000];
        memory.prg_ram[offset..offset + image.len()].copy_from_slice(image);
        Some(memory)
    }
}
