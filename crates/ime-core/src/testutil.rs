//! Test helpers: the Mozc-format subset dictionary under `data/test/`.

use ime_dict::mozc::{parse_connection_single_column, parse_dictionary_tsv};
use ime_dict::pos::parse_id_def;
use ime_dict::{Dictionary, DictionaryBuilder};

pub fn subset_dictionary() -> Dictionary {
    let mut b = DictionaryBuilder::new();
    for text in [
        include_str!("../../../data/test/dictionary00.txt"),
        include_str!("../../../data/test/dictionary01.txt"),
    ] {
        b.add_entries(parse_dictionary_tsv(text).0);
    }
    b.set_connection(
        parse_connection_single_column(include_str!(
            "../../../data/test/connection_single_column.txt"
        ))
        .expect("test connection matrix"),
    );
    b.set_pos_names(parse_id_def(include_str!("../../../data/test/id.def")).expect("test id.def"));
    Dictionary::from_bytes(b.build().expect("build test dictionary")).expect("load test dictionary")
}
