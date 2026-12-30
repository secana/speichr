use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::parse::Nothing;
use syn::{ItemFn, parse_macro_input};

/// Runs the async test function once on SQLite and once on PostgreSQL, each
/// time with a fresh, migrated database from `speichr_test_db::TestDb`. The
/// function takes `&speichr_test_db::TestDb`.
#[proc_macro_attribute]
pub fn db_test(attr: TokenStream, stream: TokenStream) -> TokenStream {
    parse_macro_input!(attr as Nothing);
    let function = parse_macro_input!(stream as ItemFn);
    let name = &function.sig.ident;
    let sqlite_name = format_ident!("sqlite_{name}");
    let postgres_name = format_ident!("postgres_{name}");

    quote! {
        #function

        #[tokio::test]
        async fn #sqlite_name() {
            let test_db = speichr_test_db::TestDb::sqlite().await;
            #name(&test_db).await;
        }

        #[tokio::test]
        async fn #postgres_name() {
            let test_db = speichr_test_db::TestDb::postgres().await;
            #name(&test_db).await;
        }
    }
    .into()
}
