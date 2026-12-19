wit_bindgen::generate!({path:"lists.wit",world:"lists"});
struct Lists;
fn reverse<T>(mut x: Vec<T>) -> Result<Vec<T>, String> {
    x.reverse();
    Ok(x)
}
impl Guest for Lists {
    fn reverse_bools(x: Vec<bool>) -> Result<Vec<bool>, String> {
        reverse(x)
    }
    fn reverse_maybe_bools(x: Vec<Option<bool>>) -> Result<Vec<Option<bool>>, String> {
        reverse(x)
    }
    fn reverse_u8s(x: Vec<u8>) -> Result<Vec<u8>, String> {
        reverse(x)
    }
    fn reverse_maybe_u8s(x: Vec<Option<u8>>) -> Result<Vec<Option<u8>>, String> {
        reverse(x)
    }
    fn reverse_u32s(x: Vec<u32>) -> Result<Vec<u32>, String> {
        reverse(x)
    }
    fn reverse_maybe_u32s(x: Vec<Option<u32>>) -> Result<Vec<Option<u32>>, String> {
        reverse(x)
    }
    fn reverse_u64s(x: Vec<u64>) -> Result<Vec<u64>, String> {
        reverse(x)
    }
    fn reverse_maybe_u64s(x: Vec<Option<u64>>) -> Result<Vec<Option<u64>>, String> {
        reverse(x)
    }
    fn reverse_s32s(x: Vec<i32>) -> Result<Vec<i32>, String> {
        reverse(x)
    }
    fn reverse_maybe_s32s(x: Vec<Option<i32>>) -> Result<Vec<Option<i32>>, String> {
        reverse(x)
    }
    fn reverse_s64s(x: Vec<i64>) -> Result<Vec<i64>, String> {
        reverse(x)
    }
    fn reverse_maybe_s64s(x: Vec<Option<i64>>) -> Result<Vec<Option<i64>>, String> {
        reverse(x)
    }
    fn reverse_f64s(x: Vec<f64>) -> Result<Vec<f64>, String> {
        reverse(x)
    }
    fn reverse_maybe_f64s(x: Vec<Option<f64>>) -> Result<Vec<Option<f64>>, String> {
        reverse(x)
    }
    fn reverse_texts(x: Vec<String>) -> Result<Vec<String>, String> {
        reverse(x)
    }
    fn reverse_maybe_texts(x: Vec<Option<String>>) -> Result<Vec<Option<String>>, String> {
        reverse(x)
    }
    fn reverse_rows(x: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, String> {
        reverse(x)
    }
    fn reverse_maybe_rows(x: Vec<Option<Vec<u8>>>) -> Result<Vec<Option<Vec<u8>>>, String> {
        reverse(x)
    }
    fn lengths(rows: Vec<Option<Vec<u8>>>, add: Vec<Option<i64>>) -> Result<Vec<Option<i64>>, String> {
        if rows.len() != add.len() {
            return Err("lists of different lengths".into());
        }
        Ok(rows
            .iter()
            .zip(add)
            .map(|(row, add)| Some(row.as_ref()?.len() as i64 + add?))
            .collect())
    }
    fn spread(mut numbers: Vec<f64>, mut texts: Vec<Option<String>>, mut counts: Vec<u32>) -> Result<Three, String> {
        numbers.reverse();
        texts.reverse();
        counts.reverse();
        Ok(Three { numbers, texts, counts })
    }
    fn fail(x: Vec<Option<f64>>) -> Result<Vec<Option<f64>>, String> {
        Err(format!("failed with {} rows", x.len()))
    }
}
export!(Lists);
