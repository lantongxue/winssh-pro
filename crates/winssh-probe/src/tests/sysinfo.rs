use super::*;

#[test]
fn parse_sysinfo_extracts_all_sections() {
    let raw = "\
##os
Ubuntu 24.04.1 LTS
##kernel
6.8.0-49-generic
##arch
x86_64
##cpu
AMD EPYC 7443P 24-Core Processor
##vcpu
8
##end
";
    let info = parse_sysinfo(raw);
    assert_eq!(info.os.as_ref(), "Ubuntu 24.04.1 LTS");
    assert_eq!(info.kernel.as_ref(), "6.8.0-49-generic");
    assert_eq!(info.arch.as_ref(), "x86_64");
    assert_eq!(info.cpu_model.as_ref(), "AMD EPYC 7443P 24-Core Processor");
    assert_eq!(info.vcpu, 8);
}

#[test]
fn parse_sysinfo_handles_partial_or_empty_output() {
    let info = parse_sysinfo("##os\nAlpine Linux 3.20\n##vcpu\ninvalid\n##end");
    assert_eq!(info.os.as_ref(), "Alpine Linux 3.20");
    assert_eq!(info.vcpu, 0);
    assert!(info.cpu_model.is_empty());
}
