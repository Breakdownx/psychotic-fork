//! Windows: the physical adapter that holds the default route, and whether a
//! tunnel holds one too. «Проверить маршрут к Google» reads a connection whose
//! local address is on any other adapter as going through the VPN.
//! Linux and macOS answer the same question natively (`netif`).

use crate::utils::powershell;

#[derive(Debug, Clone)]
pub struct Egress {
    pub if_index: u32,
    /// True when some non-physical adapter also holds a default route - i.e. a
    /// tunnel is up.
    pub vpn_active: bool,
}

/// `ifIndex|gateway|vpn`. The gateway itself is not kept, but an interface
/// without one is not an internet-facing link, so its presence still decides
/// whether the line describes a usable egress.
fn parse_egress(line: &str) -> Option<Egress> {
    let mut parts = line.trim().split('|');
    let if_index = parts.next()?.trim().parse::<u32>().ok()?;
    let gateway = parts.next()?.trim();
    let vpn = parts.next()?.trim();

    if gateway.is_empty() || gateway == "-" {
        return None;
    }
    Some(Egress {
        if_index,
        vpn_active: vpn.eq_ignore_ascii_case("true"),
    })
}

/// The default route that belongs to real hardware. `Get-NetAdapter -Physical`
/// drops WireGuard/TAP tunnels and the Hyper-V/VMware virtual switches in one
/// go, and requiring a real next hop drops host-only adapters, which carry a
/// gateway address but no default route.
pub fn detect() -> Option<Egress> {
    const SCRIPT: &str = "\
$phys=@(Get-NetAdapter -Physical -ErrorAction SilentlyContinue | \
  Where-Object {$_.Status -eq 'Up'} | ForEach-Object {$_.ifIndex}); \
$def=@(Get-NetRoute -DestinationPrefix '0.0.0.0/0' -PolicyStore ActiveStore -ErrorAction SilentlyContinue); \
$mine=@($def | Where-Object {$phys -contains $_.ifIndex -and $_.NextHop -ne '0.0.0.0'}); \
if ($mine.Count -eq 0) { 'none' } else { \
  $best=$mine | Sort-Object {[int]$_.RouteMetric + \
    [int](Get-NetIPInterface -InterfaceIndex $_.ifIndex -AddressFamily IPv4 \
      -ErrorAction SilentlyContinue).InterfaceMetric} | Select-Object -First 1; \
  $vpn=@($def | Where-Object {$phys -notcontains $_.ifIndex}).Count -gt 0; \
  '{0}|{1}|{2}' -f $best.ifIndex,$best.NextHop,$vpn }";

    let out = powershell(SCRIPT)?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .and_then(parse_egress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egress_line_is_parsed() {
        let eg = parse_egress("17|192.168.0.1|True").expect("parses");
        assert_eq!(eg.if_index, 17);
        assert!(eg.vpn_active);

        let plain = parse_egress(" 12|10.0.0.1|False ").expect("parses");
        assert!(!plain.vpn_active);
    }

    #[test]
    fn egress_line_rejects_garbage() {
        assert!(parse_egress("none").is_none());
        assert!(parse_egress("").is_none());
        assert!(parse_egress("17|-|False").is_none());
        assert!(parse_egress("17|192.168.0.1").is_none());
    }
}
