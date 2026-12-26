use std::net::Ipv4Addr;

use sqlx::postgres::PgConnectOptions;
use url::Url;

const DATABASE_HOST: &str = "127.0.0.1";
const DATABASE_PATH: &str = "/betterguests_test";
const SHARED_TEST_PORT: u16 = 55432;

fn is_throwaway(url: &Url) -> bool {
    matches!(url.scheme(), "postgres" | "postgresql")
        && url.host_str() == Some(DATABASE_HOST)
        && url.path() == DATABASE_PATH
        && url.port().is_some_and(|port| port != SHARED_TEST_PORT)
        && url.query_pairs().all(|(name, _)| name == "sslmode")
}

pub fn throwaway_database(
    variable: &str,
    value: Option<String>,
) -> Result<PgConnectOptions, String> {
    let refusal = || {
        format!(
            "{variable} must name {DATABASE_HOST}, a port other than {SHARED_TEST_PORT}, and the database betterguests_test"
        )
    };
    let value = value.ok_or_else(refusal)?;
    let url = Url::parse(&value).map_err(|_| refusal())?;
    if !is_throwaway(&url) {
        return Err(refusal());
    }
    let options: PgConnectOptions = value.parse().map_err(|_| refusal())?;
    Ok(options.hostaddr(Ipv4Addr::LOCALHOST))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_throwaway_database_on_this_computer_is_accepted() {
        let url = "postgres://app:secret@127.0.0.1:61234/betterguests_test?sslmode=disable";
        let options = throwaway_database("DATABASE", Some(url.to_owned())).unwrap();
        assert_eq!(options.get_host(), "127.0.0.1");
        assert_eq!(options.get_port(), 61234);
        assert_eq!(options.get_database(), Some("betterguests_test"));
        assert!(options.get_socket().is_none());
    }

    #[test]
    fn every_other_database_is_refused_and_no_address_is_echoed() {
        assert!(throwaway_database("DATABASE", None).is_err());
        for url in [
            "",
            "not an address",
            "mysql://app:secret@127.0.0.1:61234/betterguests_test",
            "postgres://app:secret@127.0.0.1:61234/betterguests",
            "postgres://app:secret@127.0.0.1:61234/betterguests_test2",
            "postgres://app:secret@127.0.0.1:61234/",
            "postgres://app:secret@db.secret.example.com:61234/betterguests_test",
            "postgres://app:secret@localhost:61234/betterguests_test",
            "postgres://app:secret@127.0.0.1.secret.example.com:61234/betterguests_test",
            "postgres://127.0.0.1:secret@secret.example.com:61234/betterguests_test",
            "postgres://app:secret@127.0.0.1/betterguests_test",
            "postgres://app:secret@127.0.0.1:55432/betterguests_test",
            "postgres://app:secret@127.0.0.1:61234/betterguests_test?host=secret.example.com",
            "postgres://app:secret@127.0.0.1:61234/betterguests_test?hostaddr=8.8.8.8",
            "postgres://app:secret@127.0.0.1:61234/betterguests_test?port=55432",
            "postgres://app:secret@127.0.0.1:61234/betterguests_test?dbname=railway",
        ] {
            let refusal = throwaway_database("DATABASE", Some(url.to_owned())).unwrap_err();
            assert!(!refusal.contains("secret"), "{refusal}");
        }
    }
}
