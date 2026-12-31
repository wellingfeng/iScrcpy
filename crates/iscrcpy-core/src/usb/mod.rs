//! Low-level Windows USB transport for QuickTime CMIO (`0xFF/0x2A`) and coexistent USBMux (`0xFF/0xFE`).

pub mod driver;
pub mod libusb0;
pub mod usbmux_bridge;
