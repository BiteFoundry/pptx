//! Office Math inside a text line.
use bitefoundry_pptx::OmmlNode;

const SUP: [(char, char); 15] = [
    ('0', '⁰'),
    ('1', '¹'),
    ('2', '²'),
    ('3', '³'),
    ('4', '⁴'),
    ('5', '⁵'),
    ('6', '⁶'),
    ('7', '⁷'),
    ('8', '⁸'),
    ('9', '⁹'),
    ('+', '⁺'),
    ('-', '⁻'),
    ('=', '⁼'),
    ('n', 'ⁿ'),
    ('i', 'ⁱ'),
];
const SUB: [(char, char); 13] = [
    ('0', '₀'),
    ('1', '₁'),
    ('2', '₂'),
    ('3', '₃'),
    ('4', '₄'),
    ('5', '₅'),
    ('6', '₆'),
    ('7', '₇'),
    ('8', '₈'),
    ('9', '₉'),
    ('+', '₊'),
    ('-', '₋'),
    ('=', '₌'),
];

/// The equation as one line of text in the linear format: a/b, x², √(x), ∑_(i=1)^n.
pub fn layout_omml_inline(node: &OmmlNode) -> String {
    let mut out = String::new();
    linear(node, &mut out);
    out
}

fn group(node: &OmmlNode, out: &mut String) {
    let s = layout_omml_inline(node);
    if s.chars().count() > 1 {
        out.push('(');
        out.push_str(&s);
        out.push(')');
    } else {
        out.push_str(&s);
    }
}

fn script(node: &OmmlNode, table: &[(char, char)], mark: char, out: &mut String) {
    let s = layout_omml_inline(node);
    let mapped: Option<String> = s
        .chars()
        .map(|c| table.iter().find(|(k, _)| *k == c).map(|(_, v)| *v))
        .collect();
    match mapped {
        Some(m) if !m.is_empty() => out.push_str(&m),
        _ => {
            out.push(mark);
            group(node, out);
        }
    }
}

fn linear(node: &OmmlNode, out: &mut String) {
    use OmmlNode::*;
    match node {
        Run(t) => out.push_str(t),
        Seq(items) => items.iter().for_each(|n| linear(n, out)),
        Fraction { num, den } => {
            group(num, out);
            out.push('/');
            group(den, out);
        }
        Sup { base, sup } => {
            linear(base, out);
            script(sup, &SUP, '^', out);
        }
        Sub { base, sub } => {
            linear(base, out);
            script(sub, &SUB, '_', out);
        }
        SubSup { base, sub, sup } => {
            linear(base, out);
            script(sub, &SUB, '_', out);
            script(sup, &SUP, '^', out);
        }
        Radical { degree, base } => {
            if let Some(d) = degree {
                script(d, &SUP, '^', out);
            }
            out.push('√');
            group(base, out);
        }
        Delim { open, close, items } => {
            out.push_str(open);
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push('|');
                }
                linear(item, out);
            }
            out.push_str(close);
        }
        Matrix(rows) => {
            out.push('[');
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    out.push_str("; ");
                }
                for (j, cell) in row.iter().enumerate() {
                    if j > 0 {
                        out.push(' ');
                    }
                    linear(cell, out);
                }
            }
            out.push(']');
        }
        Nary { op, sub, sup, base } => {
            out.push_str(op);
            if let Some(s) = sub {
                script(s, &SUB, '_', out);
            }
            if let Some(s) = sup {
                script(s, &SUP, '^', out);
            }
            out.push(' ');
            linear(base, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use OmmlNode::*;
    fn run(s: &str) -> Box<OmmlNode> {
        Box::new(Run(s.into()))
    }
    #[test]
    fn linear_format() {
        let eq = Seq(vec![
            Sup {
                base: run("x"),
                sup: run("2"),
            },
            Run("+".into()),
            Fraction {
                num: run("a+b"),
                den: run("c"),
            },
            Radical {
                degree: None,
                base: run("y"),
            },
        ]);
        assert_eq!(layout_omml_inline(&eq), "x²+(a+b)/c√y");
    }
}
