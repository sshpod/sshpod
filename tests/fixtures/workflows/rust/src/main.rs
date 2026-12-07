fn greeting() -> &'static str {
    "Hello from sshpod"
}

fn main() {
    println!("{}", greeting());
}

#[cfg(test)]
mod tests {
    #[test]
    fn greets_the_workspace() {
        assert_eq!(super::greeting(), "Hello from sshpod");
    }
}
