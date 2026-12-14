//! Bounds-checked bank-window helpers shared by mapper implementations.

use nes_hardware::BusRead;

pub fn bank_offset(
    bank: usize,
    window_size: usize,
    offset: usize,
    data_len: usize,
) -> Option<usize> {
    if window_size == 0 || offset >= window_size || data_len == 0 {
        return None;
    }
    let bank_count = data_len.div_ceil(window_size);
    if bank >= bank_count {
        return None;
    }
    bank.checked_mul(window_size)?
        .checked_add(offset)
        .filter(|&index| index < data_len)
}

pub fn read_bank(data: &[u8], bank: usize, window_size: usize, offset: usize) -> BusRead {
    bank_offset(bank, window_size, offset, data.len())
        .and_then(|index| data.get(index).copied())
        .map_or(BusRead::OPEN, BusRead::full)
}
