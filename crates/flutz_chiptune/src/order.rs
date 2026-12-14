/// Automatic subsong order: the header's starting song, then numeric order to the last subsong.
/// There is no wrap; NSFe/NSF2 playlist chunks are not used for ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubsongOrder {
    songs: u8,
    first: u8,
}

impl SubsongOrder {
    /// `starting_song` is zero-based; an out-of-range value starts at subsong 0.
    pub fn new(songs: u8, starting_song: u8) -> Self {
        let first = if starting_song < songs {
            starting_song
        } else {
            0
        };
        Self { songs, first }
    }

    pub fn songs(self) -> u8 {
        self.songs
    }

    /// Zero-based first subsong played when the file loads.
    pub fn first(self) -> u8 {
        self.first
    }

    /// Subsong after `current`, or `None` after the last (end of file).
    pub fn next(self, current: u8) -> Option<u8> {
        current.checked_add(1).filter(|&next| next < self.songs)
    }

    /// Zero-based subsongs played automatically from load to end of file.
    pub fn iter(self) -> impl Iterator<Item = u8> {
        self.first..self.songs
    }
}
