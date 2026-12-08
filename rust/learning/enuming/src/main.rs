use std::fmt;

enum EIpAddr {
   V4(String),
   V6(String), 
}

impl fmt::Display for EIpAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EIpAddr::V4(ip) => write!(f, "EIpV4::{}", ip),
            EIpAddr::V6(ip) => write!(f, "EIpV6::{}", ip),
        }
    }
}

#[derive(Debug)]
enum IpAddrKind {
    V4,
    V6,
}

impl fmt::Display for IpAddrKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IpAddrKind::V4 => write!(f, "EIpV4"),
            IpAddrKind::V6 => write!(f, "EIpV6"),
        }
    }
}

#[derive(Debug)]
struct IpAddr {
    kind: IpAddrKind,
    address: String,
}

enum ComplexEnum {
    V1(EIpAddr),
    V2(IpAddr),
}

impl fmt::Display for ComplexEnum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ComplexEnum::V1(ip) => write!(f, "{}", ip.to_string()),
            ComplexEnum::V2(ip) => write!(f, "{}", ip.to_string()),
        }
    }
}

fn main() {
    let my_ip = IpAddr {
        kind: IpAddrKind::V4,
        address: "127.0.0.1".to_string(),
    };

    println!("{}", my_ip.kind.to_string());
    
    let ip_v4 = EIpAddr::V4("127.0.0.1".to_string());
    
    println!("{}", ip_v4.to_string());
    
    let complex_v1 = ComplexEnum::V1(ip_v4);
    
    println!("{}", complex_v1.to_string());
}
