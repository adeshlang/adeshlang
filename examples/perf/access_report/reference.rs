fn main() -> std::io::Result<()> {
    let data = std::fs::read_to_string("access.tsv")?;
    let (mut success, mut client, mut server, mut checkout, mut slow, mut invalid) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for line in data.split('\n').filter(|s| !s.is_empty()) {
        let mut fields = line.split('\t');
        let route = fields.next().unwrap();
        let (Some(code), Some(latency), None) = (fields.next(), fields.next(), fields.next())
        else {
            invalid += 1;
            continue;
        };
        match code {
            "200" | "201" => success += 1,
            "403" | "404" => client += 1,
            "500" | "503" => {
                server += 1;
                checkout += usize::from(route == "/checkout");
            }
            _ => {
                invalid += 1;
                continue;
            }
        }
        slow += usize::from(latency == "slow");
    }
    println!(
        "success {success}\nclient_errors {client}\nserver_errors {server}\ncheckout_failures {checkout}\nslow {slow}\ninvalid {invalid}"
    );
    Ok(())
}
