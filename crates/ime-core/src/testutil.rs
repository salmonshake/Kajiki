//! Test helpers: the Mozc-format subset dictionary under `data/test/`.

use ime_dict::boundary::parse_boundary_def;
use ime_dict::mozc::{parse_connection_single_column, parse_dictionary_tsv};
use ime_dict::mozc_extra::parse_collocations;
use ime_dict::pos::parse_id_def;
use ime_dict::segmenter::{compile_boundaries, parse_segmenter_def};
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
    let pos_names = parse_id_def(include_str!("../../../data/test/id.def")).expect("test id.def");
    let rules = parse_segmenter_def(include_str!("../../../data/test/segmenter.def"))
        .expect("test segmenter.def");
    b.set_boundaries(compile_boundaries(&rules, &pos_names).expect("test boundaries"));
    b.set_penalties(
        parse_boundary_def(include_str!("../../../data/test/boundary.def"), &pos_names)
            .expect("test boundary.def"),
    );
    b.set_pos_names(pos_names);
    b.set_collocations(parse_collocations(include_str!(
        "../../../data/test/collocation.txt"
    )));
    Dictionary::from_bytes(b.build().expect("build test dictionary")).expect("load test dictionary")
}
