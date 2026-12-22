//! Wire protocol constants for RPC.g1a over Casio USB bulk (big-endian).

pub(crate) const REQ_MAGIC: [u8; 4] = *b"SHRP";
pub(crate) const RESP_MAGIC: [u8; 4] = *b"SHOK";

pub(crate) const CMD_PING: u8 = 0x01;
pub(crate) const CMD_READ_MEM: u8 = 0x02;
pub(crate) const CMD_WRITE_MEM: u8 = 0x03;
pub(crate) const CMD_EXEC: u8 = 0x04;
pub(crate) const CMD_INFO: u8 = 0x05;
pub(crate) const CMD_QUIT: u8 = 0xFF;

pub(crate) const STATUS_OK: u8 = 0x00;
pub(crate) const STATUS_ERR: u8 = 0x01;
pub(crate) const STATUS_EXEC_EXCEPTION: u8 = 0x02;

pub(crate) const EXEC_FLAG_UNCACHED: u32 = 1 << 0;
pub(crate) const EXEC_FLAG_CATCH_EXC: u32 = 1 << 1;

pub(crate) const MAX_PAYLOAD: u32 = 14_000;
pub(crate) const MAX_OUT: u32 = 4096;
