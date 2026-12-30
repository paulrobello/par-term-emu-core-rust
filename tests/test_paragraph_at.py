from par_term_emu_core_rust import Terminal


def test_an_empty_row_belongs_to_no_paragraph():
    term = Terminal(20, 7)
    term.process_str("one\r\ntwo\r\n\r\nthree")
    assert term.get_paragraph_at(2) == ""
    assert term.get_paragraph_at(3).rstrip() == "three"
