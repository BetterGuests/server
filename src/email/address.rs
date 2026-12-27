const SPECIALS: &str = "()<>[]:;@\\,\"";

struct Parser<'a> {
    rest: &'a str,
}

fn is_atom_text(character: char) -> bool {
    !character.is_control() && character != ' ' && !SPECIALS.contains(character)
}

impl<'a> Parser<'a> {
    fn skip_space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t']);
    }

    fn consume(&mut self, wanted: char) -> bool {
        match self.rest.strip_prefix(wanted) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn skip_comments(&mut self) -> bool {
        self.skip_space();
        while self.consume('(') {
            let mut depth = 1;
            let mut characters = self.rest.char_indices();
            while depth > 0 {
                match characters.next() {
                    Some((_, '\\')) => {
                        characters.next();
                    }
                    Some((_, '(')) => depth += 1,
                    Some((_, ')')) => depth -= 1,
                    Some(_) => {}
                    None => return false,
                }
            }
            self.rest = characters.as_str();
            self.skip_space();
        }
        true
    }

    fn atom(&mut self, permissive: bool) -> Option<&'a str> {
        let end = self
            .rest
            .find(|character| !is_atom_text(character))
            .unwrap_or(self.rest.len());
        let (atom, rest) = self.rest.split_at(end);
        let misplaced_dot = atom.starts_with('.') || atom.ends_with('.') || atom.contains("..");
        if atom.is_empty() || (!permissive && misplaced_dot) {
            return None;
        }
        self.rest = rest;
        Some(atom)
    }

    fn quoted(&mut self) -> Option<()> {
        let mut characters = self.rest.strip_prefix('"')?.chars();
        loop {
            match characters.next()? {
                '"' => break,
                '\\' => {
                    let escaped = characters.next()?;
                    if escaped.is_control() && escaped != '\t' {
                        return None;
                    }
                }
                character if character.is_control() && character != '\t' => return None,
                _ => {}
            }
        }
        self.rest = characters.as_str();
        Some(())
    }

    fn domain_literal(&mut self) -> Option<()> {
        let inner = self.rest.strip_prefix('[')?;
        let (literal, rest) = inner.split_once(']')?;
        literal.parse::<std::net::IpAddr>().ok().or_else(|| {
            literal
                .strip_prefix("IPv6:")
                .and_then(|address| address.parse().ok())
        })?;
        self.rest = rest;
        Some(())
    }

    fn address_spec(&mut self) -> Option<()> {
        let start = self.rest;
        let parsed = self.address_spec_parts();
        if parsed.is_none() {
            self.rest = start;
        }
        parsed
    }

    fn address_spec_parts(&mut self) -> Option<()> {
        self.skip_space();
        if self.rest.starts_with('"') {
            self.quoted()?;
        } else {
            self.atom(false)?;
        }
        if !self.consume('@') {
            return None;
        }
        self.skip_space();
        if self.rest.starts_with('[') {
            self.domain_literal()
        } else {
            self.atom(false).map(|_| ())
        }
    }

    fn phrase(&mut self) -> Option<()> {
        let mut words = 0;
        loop {
            if words > 0 && !self.skip_comments() {
                return None;
            }
            self.skip_space();
            let word = if self.rest.starts_with('"') {
                self.quoted()
            } else {
                self.atom(true).map(|_| ())
            };
            if word.is_none() {
                break;
            }
            words += 1;
        }
        (words > 0).then_some(())
    }

    fn address(&mut self) -> Option<()> {
        self.skip_space();
        if self.address_spec().is_some() {
            self.skip_space();
            return self.skip_comments().then_some(());
        }
        if !self.rest.starts_with('<') {
            self.phrase()?;
        }
        self.skip_space();
        if self.consume(':') {
            self.skip_space();
            self.address()?;
            self.skip_space();
            return self.consume(';').then_some(());
        }
        if !self.consume('<') {
            return None;
        }
        self.address_spec()?;
        self.consume('>').then_some(())
    }
}

pub(crate) fn is_valid(value: &str) -> bool {
    let mut parser = Parser { rest: value };
    parser.address().is_some() && parser.skip_comments() && parser.rest.is_empty()
}
