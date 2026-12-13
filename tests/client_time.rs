use podbag::client::time::epoch_of;

#[test]
fn rejects_days_past_the_end_of_the_month() {
    assert_eq!(epoch_of("2023-04-31T00:00:00Z"), None);
    assert_eq!(epoch_of("2023-02-29T00:00:00Z"), None);
    assert_eq!(epoch_of("1900-02-29T00:00:00Z"), None);
    assert_eq!(epoch_of("2024-02-29T00:00:00Z"), Some(1_709_164_800.0));
    assert_eq!(epoch_of("2000-02-29T00:00:00Z"), Some(951_782_400.0));
    assert_eq!(epoch_of("2023-04-30T00:00:00Z"), Some(1_682_812_800.0));
}
