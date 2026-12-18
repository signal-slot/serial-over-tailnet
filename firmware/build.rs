fn main() {
    embuild::espidf::sysenv::output();
    let feature = |name: &str| std::env::var_os(format!("CARGO_FEATURE_{name}")).is_some();
    let xiao = feature("BOARD_XIAO_S3") || feature("BOARD_XIAO_C3");
    let rt1170_reset = feature("BOARD_RT1170_RESET");
    // `board_xiao`: one of the Seeed Studio XIAO boards.
    // `usb_host`: the native USB port can be a USB host for the target; on
    // the others it stays the console.
    // `uart_link`: a UART to the target is bridged (the adapter board's
    // header, the XIAO's D10 and D9).
    for cfg in ["board_xiao", "usb_host", "uart_link"] {
        println!("cargo:rustc-check-cfg=cfg({cfg})");
    }
    if xiao {
        println!("cargo:rustc-cfg=board_xiao");
    }
    if !xiao && !rt1170_reset {
        println!("cargo:rustc-cfg=usb_host");
    }
    if xiao || feature("BOARD_ADAPTER") {
        println!("cargo:rustc-cfg=uart_link");
    }
}
