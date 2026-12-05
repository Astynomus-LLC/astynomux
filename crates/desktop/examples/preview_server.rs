//! Run in an Astynomux terminal. The page itself reports exact CSS viewport
//! matches via ordinary image requests; no JavaScript or shell test hooks.
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::Path,
    time::Duration,
};

const PAGE: &str = r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Layout bench</title>
<style>
*{box-sizing:border-box}body{margin:0;background:#f4f3ed;color:#192e31;font:18px/1.5 system-ui,sans-serif}main{padding:8vw 6vw}header{border-bottom:2px solid #245658;padding-bottom:1rem}small{font-weight:650;text-transform:uppercase;letter-spacing:.12em;color:#34666a}h1{font-size:clamp(36px,6vw,70px);line-height:1.05;margin:.5em 0 .3em}p{margin:0}section{display:grid;gap:12px;margin-top:24px}article{background:#d7e7df;padding:20px;border-radius:8px}article+article{background:#e6ded3}strong,output{display:block;font-size:1.4rem}footer{margin-top:24px;color:#42605d}output::after{content:"Custom width"}
@media(min-width:600px){section{grid-template-columns:1fr 1fr}}
@media(width:390px){output::after{content:"390 CSS px";background-image:url('/width/390?load=$LOAD')}}
@media(width:768px){output::after{content:"768 CSS px";background-image:url('/width/768?load=$LOAD')}}
@media(width:1280px){output::after{content:"1280 CSS px";background-image:url('/width/1280?load=$LOAD')}}
</style><main><header><small>Local development</small><h1>Layout bench</h1><p>Resize the viewport or reload the page.</p></header><section><article>Viewport<output></output></article><article>Server response<strong>#$LOAD</strong></article></section><footer>Served on loopback · No external assets</footer></main></html>"#;

fn serve(mut socket: TcpStream, file: Option<&Path>, loads: &mut u64) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut input = BufReader::new((&socket).take(8192));
    let mut request = String::new();
    input.read_line(&mut request)?;
    let Some(path) = request
        .strip_prefix("GET ")
        .and_then(|s| s.split_once(' '))
        .map(|p| p.0)
    else {
        return Ok(());
    };
    let mut header = String::new();
    loop {
        header.clear();
        if input.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
    }
    let (status, body) = if path.split('?').next() == Some("/") {
        *loads += 1;
        println!("GET /  ->  response #{}", *loads);
        (
            "200 OK",
            match file {
                Some(path) => fs::read_to_string(path)?,
                None => PAGE.replace("$LOAD", &loads.to_string()),
            },
        )
    } else if let Some(width) = path.strip_prefix("/width/") {
        println!("CSS match: {width}");
        ("204 No Content", String::new())
    } else {
        ("404 Not Found", String::new())
    };
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn main() -> io::Result<()> {
    let file = env::args_os().nth(1);
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    println!("Local: http://{}/", server.local_addr()?);
    let mut loads = 0;
    for socket in server.incoming() {
        if let Err(e) = serve(socket?, file.as_deref().map(Path::new), &mut loads) {
            eprintln!("request: {e}");
        }
    }
    Ok(())
}
