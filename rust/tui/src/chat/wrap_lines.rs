pub fn wrap_lines(text: &str, max_width: u16) -> Vec<String> {
    let text_lines = text.split('\n');
    let mut lines = Vec::new();
    for text_line in text_lines {
        let words = text_line.split_whitespace();
        let mut current_line = String::new();
        for word in words {
            if current_line.len() + word.len() + 1 > max_width as usize {
                lines.push(current_line);
                current_line = String::from(word);
            } else {
                if !current_line.is_empty() {
                    current_line += " ";
                }
                current_line += word;
            }
        }
        lines.push(current_line);
    }
    lines
}
