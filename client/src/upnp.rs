use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct UpnpMapping {
    pub external_ip: Ipv4Addr,
    pub port: u16,
    control_url: String,
    service_type: String,
    pub maybe_cgnat: bool,
}

impl UpnpMapping {
    /// Oda kapandığında modemdeki geçici UPnP port yönlendirmesini temizler.
    pub fn remove_async(self) {
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let body = format!(
                    r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body>
    <u:DeletePortMapping xmlns:u="{st}">
      <NewRemoteHost></NewRemoteHost>
      <NewExternalPort>{port}</NewExternalPort>
      <NewProtocol>TCP</NewProtocol>
    </u:DeletePortMapping>
  </s:Body>
</s:Envelope>"#,
                    st = self.service_type,
                    port = self.port
                );
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(3))
                    .build();
                if let Ok(c) = client {
                    let _ = c
                        .post(&self.control_url)
                        .header("Content-Type", "text/xml; charset=\"utf-8\"")
                        .header(
                            "SOAPAction",
                            format!("\"{}#DeletePortMapping\"", self.service_type),
                        )
                        .body(body)
                        .send()
                        .await;
                }
            });
        });
    }
}

/// Modemde UPnP IGD arayıp TCP `port` yönlendirmesi açar ve dış IPv4 adresini döndürür.
pub fn open_upnp_port_blocking(port: u16) -> Result<UpnpMapping, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("UPnP runtime hatası: {e}"))?;
    rt.block_on(open_upnp_port(port))
}

async fn open_upnp_port(port: u16) -> Result<UpnpMapping, String> {
    let local_ip = detect_lan_ipv4()
        .ok_or_else(|| "Yerel LAN IP adresi bulunamadı.".to_string())?;
    let location = discover_igd_location()?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .build()
        .map_err(|e| format!("HTTP istemci hatası: {e}"))?;

    let xml = client
        .get(&location)
        .send()
        .await
        .map_err(|e| format!("Modem XML açıklaması alınamadı: {e}"))?
        .text()
        .await
        .map_err(|e| format!("Modem XML okunamadı: {e}"))?;

    let (service_type, rel_control) = parse_wan_service(&xml)
        .ok_or_else(|| "Modemde UPnP WANIPConnection/WANPPPConnection servisi bulunamadı.".to_string())?;
    let control_url = resolve_url(&location, &rel_control)
        .ok_or_else(|| "UPnP kontrol adresi çözümlenemedi.".to_string())?;

    // 1) Dış IP adresini öğren
    let ip_soap = format!(
        r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body>
    <u:GetExternalIPAddress xmlns:u="{service_type}"/>
  </s:Body>
</s:Envelope>"#
    );
    let ip_resp = client
        .post(&control_url)
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{service_type}#GetExternalIPAddress\""))
        .body(ip_soap)
        .send()
        .await
        .map_err(|e| format!("Modem dış IP alınamadı: {e}"))?
        .text()
        .await
        .map_err(|e| format!("Dış IP cevabı okunamadı: {e}"))?;

    let ext_ip_str = extract_xml_tag(&ip_resp, "NewExternalIPAddress")
        .ok_or_else(|| "Modem geçerli bir dış IP adresi döndürmedi.".to_string())?;
    let external_ip: Ipv4Addr = ext_ip_str
        .trim()
        .parse()
        .map_err(|_| format!("Geçersiz dış IP: {ext_ip_str}"))?;

    // 2) TCP Port yönlendirmesini ekle (1 saatlik geçici kayıt)
    let add_soap = format!(
        r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body>
    <u:AddPortMapping xmlns:u="{service_type}">
      <NewRemoteHost></NewRemoteHost>
      <NewExternalPort>{port}</NewExternalPort>
      <NewProtocol>TCP</NewProtocol>
      <NewInternalPort>{port}</NewInternalPort>
      <NewInternalClient>{local_ip}</NewInternalClient>
      <NewEnabled>1</NewEnabled>
      <NewPortMappingDescription>Izleme P2P</NewPortMappingDescription>
      <NewLeaseDuration>3600</NewLeaseDuration>
    </u:AddPortMapping>
  </s:Body>
</s:Envelope>"#
    );

    let add_resp = client
        .post(&control_url)
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{service_type}#AddPortMapping\""))
        .body(add_soap)
        .send()
        .await
        .map_err(|e| format!("UPnP port açma isteği başarısız: {e}"))?;

    if !add_resp.status().is_success() {
        return Err(format!(
            "Modem UPnP port açmayı reddetti (HTTP {}). Modem arayüzünden UPnP açık mı kontrol et.",
            add_resp.status()
        ));
    }

    let [a, b, _, _] = external_ip.octets();
    let maybe_cgnat = a == 10 || (a == 100 && (64..=127).contains(&b)) || (a == 192 && b == 168);

    Ok(UpnpMapping {
        external_ip,
        port,
        control_url,
        service_type,
        maybe_cgnat,
    })
}

fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

fn discover_igd_location() -> Result<String, String> {
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("UDP soketi açılamadı: {e}"))?;
    sock.set_read_timeout(Some(Duration::from_millis(1600)))
        .map_err(|e| e.to_string())?;

    let req = concat!(
        "M-SEARCH * HTTP/1.1\r\n",
        "HOST: 239.255.255.250:1900\r\n",
        "MAN: \"ssdp:discover\"\r\n",
        "MX: 1\r\n",
        "ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n"
    );
    sock.send_to(req.as_bytes(), "239.255.255.250:1900")
        .map_err(|e| format!("UPnP keşif paketi gönderilemedi: {e}"))?;

    let mut buf = [0u8; 4096];
    let (n, _) = sock
        .recv_from(&mut buf)
        .map_err(|_| "Modemden UPnP yanıtı alınamadı (UPnP kapalı olabilir).".to_string())?;

    let text = String::from_utf8_lossy(&buf[..n]);
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("LOCATION") {
                return Ok(v.trim().to_string());
            }
        }
    }
    Err("UPnP yanıtında LOCATION başlığı bulunamadı.".into())
}

fn parse_wan_service(xml: &str) -> Option<(String, String)> {
    for target in [
        "urn:schemas-upnp-org:service:WANIPConnection:2",
        "urn:schemas-upnp-org:service:WANIPConnection:1",
        "urn:schemas-upnp-org:service:WANPPPConnection:1",
    ] {
        if let Some(pos) = xml.find(target) {
            let slice = &xml[pos..];
            let end_service = slice.find("</service>").unwrap_or(slice.len());
            let block = &slice[..end_service];
            if let Some(ctrl) = extract_xml_tag(block, "controlURL") {
                return Some((target.to_string(), ctrl));
            }
        }
    }
    None
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let rest = &xml[start..];
    let end = rest.find(&close)?;
    Some(rest[..end].trim().to_string())
}

fn resolve_url(base: &str, rel: &str) -> Option<String> {
    let r = rel.trim();
    if r.starts_with("http://") || r.starts_with("https://") {
        return Some(r.to_string());
    }
    let without_scheme = base.strip_prefix("http://")?;
    let host_port = without_scheme.split('/').next()?;
    if r.starts_with('/') {
        Some(format!("http://{host_port}{r}"))
    } else {
        Some(format!("http://{host_port}/{r}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_upnp_service_and_external_ip() {
        let sample = r#"
        <service>
          <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
          <controlURL>/ctl/IPConn</controlURL>
        </service>
        "#;
        let (st, ctrl) = parse_wan_service(sample).unwrap();
        assert_eq!(st, "urn:schemas-upnp-org:service:WANIPConnection:1");
        assert_eq!(
            resolve_url("http://192.168.1.1:5000/rootDesc.xml", &ctrl).as_deref(),
            Some("http://192.168.1.1:5000/ctl/IPConn")
        );

        let ip_xml = "<NewExternalIPAddress>85.105.42.19</NewExternalIPAddress>";
        assert_eq!(
            extract_xml_tag(ip_xml, "NewExternalIPAddress").as_deref(),
            Some("85.105.42.19")
        );
    }
}
