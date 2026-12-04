use super::error::{OpenSrsError, Result};
use super::types::*;

use quick_xml::escape::unescape as unescape_xml;

/// Decode and unescape a `BytesText` event into an owned, trimmed `String`.
///
/// Since `quick-xml` 0.42, `BytesText` holds already-decoded UTF-8 and derefs
/// to the raw (still escaped) `&str`, so we only need the free function
/// `quick_xml::escape::unescape` to resolve entities like `&amp;`. A malformed
/// entity is an error rather than silently becoming an empty string.
fn text_event_to_string(e: &quick_xml::events::BytesText<'_>) -> Result<String> {
    unescape_xml(e)
        .map(|s| s.trim().to_string())
        .map_err(|err| OpenSrsError::XmlDeserialize(format!("XML unescape error: {}", err)))
}

/// Event reader that hands each run of character data back as one `Text`.
///
/// Since `quick-xml` 0.38 the reader reports an entity such as `&amp;` as its
/// own `GeneralRef` event, splitting the text around it. Our parsers treat
/// each `Text` as a whole value, so `Smith &amp; Sons` would come out as just
/// `Sons`. This joins consecutive `Text` and `GeneralRef` events back into the
/// original escaped text, which `text_event_to_string` then unescapes once.
///
/// Text is not trimmed by the reader, because trimming each piece would eat
/// the spaces around an entity; `text_event_to_string` trims the joined text.
struct MergedEvents<'a> {
    reader: quick_xml::Reader<&'a [u8]>,
    pending: Option<quick_xml::events::Event<'a>>,
}

impl<'a> MergedEvents<'a> {
    fn new(xml: &'a str) -> Self {
        Self {
            reader: quick_xml::Reader::from_str(xml),
            pending: None,
        }
    }

    fn next(&mut self) -> std::result::Result<quick_xml::events::Event<'a>, quick_xml::Error> {
        use quick_xml::events::{BytesText, Event};

        let first = match self.pending.take() {
            Some(event) => event,
            None => self.reader.read_event()?,
        };
        let mut text = match first {
            Event::Text(t) => t.into_inner().into_owned(),
            Event::GeneralRef(r) => format!("&{};", &*r),
            other => return Ok(other),
        };
        loop {
            match self.reader.read_event()? {
                Event::Text(t) => text.push_str(&t),
                Event::GeneralRef(r) => {
                    text.push('&');
                    text.push_str(&r);
                    text.push(';');
                }
                other => {
                    self.pending = Some(other);
                    break;
                }
            }
        }
        Ok(Event::Text(BytesText::from_escaped(text)))
    }
}

/// Serialize request to OpenSRS XML format
///
/// OpenSRS uses a non-standard XML structure with <dt_assoc> and <item key="..."> tags.
/// We'll use manual XML construction for now instead of fighting with serde.
pub fn serialize_request(request: &GetDomainsByExpireDateRequest) -> Result<String> {
    let mut xml = String::from(
        r#"<?xml version='1.0' encoding='UTF-8' standalone='no' ?>
<!DOCTYPE OPS_envelope SYSTEM 'ops.dtd'>
<OPS_envelope>
  <header>
    <version>0.9</version>
  </header>
  <body>
    <data_block>
      <dt_assoc>
        <item key="protocol">"#,
    );
    xml.push_str(&request.protocol);
    xml.push_str(
        r#"</item>
        <item key="object">"#,
    );
    xml.push_str(&request.object);
    xml.push_str(
        r#"</item>
        <item key="action">"#,
    );
    xml.push_str(&request.action);
    xml.push_str(
        r#"</item>
        <item key="attributes">
          <dt_assoc>
            <item key="exp_from">"#,
    );
    xml.push_str(&request.attributes.exp_from);
    xml.push_str(
        r#"</item>
            <item key="exp_to">"#,
    );
    xml.push_str(&request.attributes.exp_to);
    xml.push_str("</item>");

    if let Some(limit) = request.attributes.limit {
        xml.push_str(
            r#"
            <item key="limit">"#,
        );
        xml.push_str(&limit.to_string());
        xml.push_str("</item>");
    }

    if let Some(page) = request.attributes.page {
        xml.push_str(
            r#"
            <item key="page">"#,
        );
        xml.push_str(&page.to_string());
        xml.push_str("</item>");
    }

    xml.push_str(
        r#"
          </dt_assoc>
        </item>
      </dt_assoc>
    </data_block>
  </body>
</OPS_envelope>
"#,
    );

    Ok(xml)
}

/// Deserialize OpenSRS XML response
///
/// OpenSRS uses a dt_assoc/item structure that requires custom parsing.
pub fn deserialize_response(xml: &str) -> Result<GetDomainsByExpireDateResponse> {
    use quick_xml::events::Event;

    let mut reader = MergedEvents::new(xml);

    let mut is_success = false;
    let mut response_code = String::new();
    let mut response_text = String::new();
    let mut page = 0u32;
    let mut total = 0u32;
    let mut remainder = 0u8;
    let mut exp_domains = Vec::new();

    let mut current_key = String::new();

    // Simple state machine to track where we are in the XML
    let mut in_data_block = false;
    // Keys of the <item> elements we're currently inside, innermost last.
    let mut item_keys: Vec<String> = Vec::new();
    // True while inside <item key="exp_domains">.
    let mut in_exp_domains = false;
    // Nesting depth of <dt_assoc> elements.
    let mut assoc_depth = 0usize;
    // Each domain in the exp_domains array is its own <dt_assoc>. We open a
    // domain when that element starts and push it when the same element
    // ends, so field order and missing fields don't matter.
    let mut current_domain: Option<(usize, ExpiringDomain)> = None;

    loop {
        match reader.next() {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_string();
                if name == "data_block" {
                    in_data_block = true;
                } else if name == "item" {
                    // Extract key attribute
                    current_key.clear();
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "key" {
                            current_key = attr.value.to_string();
                        }
                    }
                    // <item key="exp_domains"> wraps a <dt_array> and has no
                    // text of its own, so switch modes when it opens.
                    if in_data_block && current_key == "exp_domains" {
                        in_exp_domains = true;
                    }
                    item_keys.push(current_key.clone());
                } else if name == "dt_assoc" {
                    assoc_depth += 1;
                    if in_exp_domains && current_domain.is_none() {
                        current_domain = Some((assoc_depth, ExpiringDomain::default()));
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if !in_data_block {
                    continue;
                }

                let text = text_event_to_string(&e)?;
                if text.is_empty() {
                    continue;
                }

                if let Some((_, ref mut domain)) = current_domain {
                    match current_key.as_str() {
                        "name" => domain.name = text,
                        "expiredate" => domain.expiredate = text,
                        "f_auto_renew" => domain.f_auto_renew = text,
                        "f_let_expire" => domain.f_let_expire = text,
                        _ => {}
                    }
                    continue;
                }

                match current_key.as_str() {
                    "is_success" => {
                        is_success = text == "1" || text.to_lowercase() == "true";
                    }
                    "response_code" => response_code = text,
                    "response_text" => response_text = text,
                    "page" => page = text.parse().unwrap_or(0),
                    "total" => total = text.parse().unwrap_or(0),
                    "remainder" => remainder = text.parse().unwrap_or(0),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name().as_ref().to_string();
                if name == "data_block" {
                    in_data_block = false;
                    in_exp_domains = false;
                } else if name == "item" {
                    if item_keys.pop().as_deref() == Some("exp_domains") {
                        in_exp_domains = false;
                    }
                    current_key.clear();
                } else if name == "dt_assoc" {
                    if matches!(current_domain, Some((depth, _)) if depth == assoc_depth)
                        && let Some((_, domain)) = current_domain.take()
                        && !domain.name.is_empty()
                    {
                        exp_domains.push(domain);
                    }
                    assoc_depth = assoc_depth.saturating_sub(1);
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(OpenSrsError::XmlDeserialize(format!(
                    "XML parse error: {}",
                    e
                )));
            }
            _ => {}
        }
    }

    Ok(GetDomainsByExpireDateResponse {
        is_success,
        response_code,
        response_text,
        attributes: GetDomainsByExpireDateResponseAttrs {
            page,
            total,
            remainder,
            exp_domains,
        },
    })
}

/// Serialize get_domain request to OpenSRS XML format
pub fn serialize_get_domain_request(request: &GetDomainRequest) -> Result<String> {
    let mut xml = String::from(
        r#"<?xml version='1.0' encoding='UTF-8' standalone='no' ?>
<!DOCTYPE OPS_envelope SYSTEM 'ops.dtd'>
<OPS_envelope>
  <header>
    <version>0.9</version>
  </header>
  <body>
    <data_block>
      <dt_assoc>
        <item key="protocol">"#,
    );
    xml.push_str(&request.protocol);
    xml.push_str(
        r#"</item>
        <item key="object">"#,
    );
    xml.push_str(&request.object);
    xml.push_str(
        r#"</item>
        <item key="action">"#,
    );
    xml.push_str(&request.action);
    xml.push_str(
        r#"</item>
        <item key="attributes">
          <dt_assoc>
            <item key="domain">"#,
    );
    xml.push_str(&request.attributes.domain);
    xml.push_str(
        r#"</item>
            <item key="type">"#,
    );
    xml.push_str(&request.attributes.req_type);
    xml.push_str(
        r#"</item>
          </dt_assoc>
        </item>
      </dt_assoc>
    </data_block>
  </body>
</OPS_envelope>
"#,
    );

    Ok(xml)
}

/// Serialize set_contact request to OpenSRS XML format
pub fn serialize_set_contact_request(request: &SetContactRequest) -> Result<String> {
    let mut xml = String::from(
        r#"<?xml version='1.0' encoding='UTF-8' standalone='no' ?>
<!DOCTYPE OPS_envelope SYSTEM 'ops.dtd'>
<OPS_envelope>
  <header>
    <version>0.9</version>
  </header>
  <body>
    <data_block>
      <dt_assoc>
        <item key="protocol">"#,
    );
    xml.push_str(&request.protocol);
    xml.push_str(
        r#"</item>
        <item key="object">"#,
    );
    xml.push_str(&request.object);
    xml.push_str(
        r#"</item>
        <item key="action">"#,
    );
    xml.push_str(&request.action);
    xml.push_str(
        r#"</item>
        <item key="attributes">
          <dt_assoc>
            <item key="domain">"#,
    );
    xml.push_str(&request.attributes.domain);
    xml.push_str(
        r#"</item>
            <item key="contact_set">
              <dt_assoc>
"#,
    );

    // Serialize each contact type if present
    if let Some(ref owner) = request.attributes.contact_set.owner {
        xml.push_str(
            r#"                <item key="owner">
                  <dt_assoc>
                    <item key="first_name">"#,
        );
        xml.push_str(&owner.first_name);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="last_name">"#,
        );
        xml.push_str(&owner.last_name);
        xml.push_str("</item>");
        if let Some(ref org) = owner.org_name {
            xml.push_str(
                r#"
                    <item key="org_name">"#,
            );
            xml.push_str(org);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="email">"#,
        );
        xml.push_str(&owner.email);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="phone">"#,
        );
        xml.push_str(&owner.phone);
        xml.push_str("</item>");
        if let Some(ref fax) = owner.fax {
            xml.push_str(
                r#"
                    <item key="fax">"#,
            );
            xml.push_str(fax);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="address1">"#,
        );
        xml.push_str(&owner.address1);
        xml.push_str("</item>");
        if let Some(ref addr2) = owner.address2 {
            xml.push_str(
                r#"
                    <item key="address2">"#,
            );
            xml.push_str(addr2);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="city">"#,
        );
        xml.push_str(&owner.city);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="state">"#,
        );
        xml.push_str(&owner.state);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="postal_code">"#,
        );
        xml.push_str(&owner.postal_code);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="country">"#,
        );
        xml.push_str(&owner.country);
        xml.push_str(
            r#"</item>
                  </dt_assoc>
                </item>
"#,
        );
    }

    if let Some(ref admin) = request.attributes.contact_set.admin {
        xml.push_str(
            r#"                <item key="admin">
                  <dt_assoc>
                    <item key="first_name">"#,
        );
        xml.push_str(&admin.first_name);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="last_name">"#,
        );
        xml.push_str(&admin.last_name);
        xml.push_str("</item>");
        if let Some(ref org) = admin.org_name {
            xml.push_str(
                r#"
                    <item key="org_name">"#,
            );
            xml.push_str(org);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="email">"#,
        );
        xml.push_str(&admin.email);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="phone">"#,
        );
        xml.push_str(&admin.phone);
        xml.push_str("</item>");
        if let Some(ref fax) = admin.fax {
            xml.push_str(
                r#"
                    <item key="fax">"#,
            );
            xml.push_str(fax);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="address1">"#,
        );
        xml.push_str(&admin.address1);
        xml.push_str("</item>");
        if let Some(ref addr2) = admin.address2 {
            xml.push_str(
                r#"
                    <item key="address2">"#,
            );
            xml.push_str(addr2);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="city">"#,
        );
        xml.push_str(&admin.city);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="state">"#,
        );
        xml.push_str(&admin.state);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="postal_code">"#,
        );
        xml.push_str(&admin.postal_code);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="country">"#,
        );
        xml.push_str(&admin.country);
        xml.push_str(
            r#"</item>
                  </dt_assoc>
                </item>
"#,
        );
    }

    if let Some(ref billing) = request.attributes.contact_set.billing {
        xml.push_str(
            r#"                <item key="billing">
                  <dt_assoc>
                    <item key="first_name">"#,
        );
        xml.push_str(&billing.first_name);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="last_name">"#,
        );
        xml.push_str(&billing.last_name);
        xml.push_str("</item>");
        if let Some(ref org) = billing.org_name {
            xml.push_str(
                r#"
                    <item key="org_name">"#,
            );
            xml.push_str(org);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="email">"#,
        );
        xml.push_str(&billing.email);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="phone">"#,
        );
        xml.push_str(&billing.phone);
        xml.push_str("</item>");
        if let Some(ref fax) = billing.fax {
            xml.push_str(
                r#"
                    <item key="fax">"#,
            );
            xml.push_str(fax);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="address1">"#,
        );
        xml.push_str(&billing.address1);
        xml.push_str("</item>");
        if let Some(ref addr2) = billing.address2 {
            xml.push_str(
                r#"
                    <item key="address2">"#,
            );
            xml.push_str(addr2);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="city">"#,
        );
        xml.push_str(&billing.city);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="state">"#,
        );
        xml.push_str(&billing.state);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="postal_code">"#,
        );
        xml.push_str(&billing.postal_code);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="country">"#,
        );
        xml.push_str(&billing.country);
        xml.push_str(
            r#"</item>
                  </dt_assoc>
                </item>
"#,
        );
    }

    if let Some(ref tech) = request.attributes.contact_set.tech {
        xml.push_str(
            r#"                <item key="tech">
                  <dt_assoc>
                    <item key="first_name">"#,
        );
        xml.push_str(&tech.first_name);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="last_name">"#,
        );
        xml.push_str(&tech.last_name);
        xml.push_str("</item>");
        if let Some(ref org) = tech.org_name {
            xml.push_str(
                r#"
                    <item key="org_name">"#,
            );
            xml.push_str(org);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="email">"#,
        );
        xml.push_str(&tech.email);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="phone">"#,
        );
        xml.push_str(&tech.phone);
        xml.push_str("</item>");
        if let Some(ref fax) = tech.fax {
            xml.push_str(
                r#"
                    <item key="fax">"#,
            );
            xml.push_str(fax);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="address1">"#,
        );
        xml.push_str(&tech.address1);
        xml.push_str("</item>");
        if let Some(ref addr2) = tech.address2 {
            xml.push_str(
                r#"
                    <item key="address2">"#,
            );
            xml.push_str(addr2);
            xml.push_str("</item>");
        }
        xml.push_str(
            r#"
                    <item key="city">"#,
        );
        xml.push_str(&tech.city);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="state">"#,
        );
        xml.push_str(&tech.state);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="postal_code">"#,
        );
        xml.push_str(&tech.postal_code);
        xml.push_str("</item>");
        xml.push_str(
            r#"
                    <item key="country">"#,
        );
        xml.push_str(&tech.country);
        xml.push_str(
            r#"</item>
                  </dt_assoc>
                </item>
"#,
        );
    }

    xml.push_str(
        r#"              </dt_assoc>
            </item>
          </dt_assoc>
        </item>
      </dt_assoc>
    </data_block>
  </body>
</OPS_envelope>
"#,
    );

    Ok(xml)
}

/// Deserialize OpenSRS get_domain all_info response
/// This is a simplified parser that extracts common fields
/// For a production system, you'd want more robust parsing
pub fn deserialize_domain_all_info(xml: &str) -> Result<GetDomainAllInfoResponse> {
    use quick_xml::events::Event;
    use std::collections::HashMap;

    let mut reader = MergedEvents::new(xml);

    let mut is_success = false;
    let mut response_code = String::new();
    let mut response_text = String::new();

    // Domain attributes
    let mut domain_name = String::new();
    let mut domain_expdate = String::new();
    let mut registry_createdate = String::new();
    let mut auto_renew = String::new();
    let mut lock_state = String::new();
    let mut whois_privacy_state = String::new();
    let mut registry_domainid = String::new();

    // Contact sets
    let mut owner_contact: Option<ContactInfo> = None;
    let mut admin_contact: Option<ContactInfo> = None;
    let mut billing_contact: Option<ContactInfo> = None;
    let mut tech_contact: Option<ContactInfo> = None;

    // Track current contact being built
    let mut current_contact_type: Option<String> = None;
    let mut current_contact: Option<ContactInfo> = None;
    // Keys of the <item> elements we're currently inside, innermost last.
    let mut item_keys: Vec<String> = Vec::new();

    // Nameservers
    let nameserver_list: Vec<NameserverInfo> = Vec::new();

    // TLD data
    let tld_data_map: HashMap<String, String> = HashMap::new();

    let mut current_key = String::new();
    let mut in_data_block = false;

    loop {
        match reader.next() {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_string();
                if name == "data_block" {
                    in_data_block = true;
                } else if name == "item" {
                    current_key.clear();
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "key" {
                            let key = attr.value.to_string();
                            current_key = key.clone();

                            // Check if entering a contact type
                            if key == "owner" || key == "admin" || key == "billing" || key == "tech"
                            {
                                current_contact_type = Some(key);
                                current_contact = Some(ContactInfo::default());
                            }
                        }
                    }
                    item_keys.push(current_key.clone());
                }
            }
            Ok(Event::Text(e)) => {
                if !in_data_block {
                    continue;
                }

                let text = text_event_to_string(&e)?;
                if text.is_empty() {
                    continue;
                }

                match current_key.as_str() {
                    "is_success" => {
                        is_success = text == "1" || text.to_lowercase() == "true";
                    }
                    "response_code" => response_code = text,
                    "response_text" => response_text = text,
                    "domain_name" => domain_name = text,
                    "domain_expdate" => domain_expdate = text,
                    "registry_createdate" => registry_createdate = text,
                    "auto_renew" => auto_renew = text,
                    "lock_state" => lock_state = text,
                    "whois_privacy_state" => whois_privacy_state = text,
                    "registry_domainid" => registry_domainid = text,
                    // Contact fields
                    "first_name" | "last_name" | "org_name" | "email" | "phone" | "fax"
                    | "address1" | "address2" | "city" | "state" | "postal_code" | "country" => {
                        if let Some(ref mut contact) = current_contact {
                            match current_key.as_str() {
                                "first_name" => contact.first_name = text,
                                "last_name" => contact.last_name = text,
                                "org_name" => contact.org_name = Some(text),
                                "email" => contact.email = text,
                                "phone" => contact.phone = text,
                                "fax" => contact.fax = Some(text),
                                "address1" => contact.address1 = text,
                                "address2" => contact.address2 = Some(text),
                                "city" => contact.city = text,
                                "state" => contact.state = text,
                                "postal_code" => contact.postal_code = text,
                                "country" => contact.country = text,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name().as_ref().to_string();
                if name == "data_block" {
                    in_data_block = false;
                } else if name == "item" {
                    // Only the contact's own <item key="owner"> (etc.) closes
                    // it; the field items nested inside it must not.
                    let closed_key = item_keys.pop();
                    current_key.clear();
                    if closed_key.is_some()
                        && closed_key == current_contact_type
                        && let (Some(contact_type), Some(contact)) =
                            (current_contact_type.take(), current_contact.take())
                    {
                        let populated_contact = Some(contact);
                        match contact_type.as_str() {
                            "owner" => owner_contact = populated_contact,
                            "admin" => admin_contact = populated_contact,
                            "billing" => billing_contact = populated_contact,
                            "tech" => tech_contact = populated_contact,
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(OpenSrsError::XmlDeserialize(format!(
                    "XML parse error: {}",
                    e
                )));
            }
            _ => {}
        }
    }

    let contact_set = ContactSet {
        owner: owner_contact,
        admin: admin_contact,
        billing: billing_contact,
        tech: tech_contact,
    };

    let tld_data = TldDataMap { data: tld_data_map };

    Ok(GetDomainAllInfoResponse {
        is_success,
        response_code,
        response_text,
        attributes: DomainAllInfo {
            domain_name,
            domain_expdate,
            registry_createdate,
            auto_renew,
            lock_state,
            whois_privacy_state,
            registry_domainid,
            contact_set,
            nameserver_list,
            tld_data,
        },
    })
}

/// Deserialize OpenSRS set_contact response
pub fn deserialize_set_contact_response(xml: &str) -> Result<SetContactResponse> {
    use quick_xml::events::Event;

    let mut reader = MergedEvents::new(xml);

    let mut is_success = false;
    let mut response_code = String::new();
    let mut response_text = String::new();

    let mut current_key = String::new();
    let mut in_data_block = false;

    loop {
        match reader.next() {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_string();
                if name == "data_block" {
                    in_data_block = true;
                } else if name == "item" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "key" {
                            current_key = attr.value.to_string();
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if !in_data_block {
                    continue;
                }

                let text = text_event_to_string(&e)?;
                if text.is_empty() {
                    continue;
                }

                match current_key.as_str() {
                    "is_success" => {
                        is_success = text == "1" || text.to_lowercase() == "true";
                    }
                    "response_code" => response_code = text,
                    "response_text" => response_text = text,
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name().as_ref().to_string();
                if name == "data_block" {
                    in_data_block = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(OpenSrsError::XmlDeserialize(format!(
                    "XML parse error: {}",
                    e
                )));
            }
            _ => {}
        }
    }

    Ok(SetContactResponse {
        is_success,
        response_code,
        response_text,
    })
}

/// Calculate Content-Length (OpenSRS requires exact byte count)
#[allow(dead_code)]
pub fn calculate_content_length(xml: &str) -> usize {
    xml.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_serialize_basic_request() {
        let request = GetDomainsByExpireDateRequest {
            protocol: "XCP".to_string(),
            object: "DOMAIN".to_string(),
            action: "GET_DOMAINS_BY_EXPIREDATE".to_string(),
            attributes: GetDomainsByExpireDateAttrs {
                exp_from: "2026-01-01".to_string(),
                exp_to: "2026-12-31".to_string(),
                limit: None,
                page: None,
            },
        };

        let xml = serialize_request(&request).unwrap();

        assert!(xml.contains("<?xml version='1.0'"));
        assert!(xml.contains("<item key=\"protocol\">XCP</item>"));
        assert!(xml.contains("<item key=\"exp_from\">2026-01-01</item>"));
        assert!(xml.contains("<item key=\"exp_to\">2026-12-31</item>"));
    }

    #[test]
    fn test_deserialize_expiring_domains_response() {
        let xml = r#"<?xml version='1.0' encoding='UTF-8' standalone='no' ?>
<!DOCTYPE OPS_envelope SYSTEM 'ops.dtd'>
<OPS_envelope>
  <header><version>0.9</version></header>
  <body>
    <data_block>
      <dt_assoc>
        <item key="is_success">1</item>
        <item key="response_code">200</item>
        <item key="response_text">Smith &amp; Sons &#38; Co</item>
        <item key="attributes">
          <dt_assoc>
            <item key="page">1</item>
            <item key="total">2</item>
            <item key="remainder">0</item>
            <item key="exp_domains">
              <dt_array>
                <item key="0">
                  <dt_assoc>
                    <item key="name">example.com</item>
                    <item key="expiredate">2026-06-01 00:00:00</item>
                    <item key="f_auto_renew">Y</item>
                    <item key="f_let_expire">N</item>
                  </dt_assoc>
                </item>
                <item key="1">
                  <dt_assoc>
                    <item key="f_auto_renew">N</item>
                    <item key="expiredate">2026-09-15 00:00:00</item>
                    <item key="name">b&amp;b-example.org</item>
                  </dt_assoc>
                </item>
              </dt_array>
            </item>
          </dt_assoc>
        </item>
      </dt_assoc>
    </data_block>
  </body>
</OPS_envelope>"#;

        let resp = deserialize_response(xml).unwrap();

        assert!(resp.is_success);
        assert_eq!(resp.response_code, "200");
        assert_eq!(resp.response_text, "Smith & Sons & Co");
        assert_eq!(resp.attributes.total, 2);
        assert_eq!(resp.attributes.remainder, 0);
        assert_eq!(resp.attributes.exp_domains.len(), 2);

        let d = &resp.attributes.exp_domains[0];
        assert_eq!(d.name, "example.com");
        assert_eq!(d.expiredate, "2026-06-01 00:00:00");
        assert_eq!(d.f_auto_renew, "Y");
        assert_eq!(d.f_let_expire, "N");

        // Fields out of order and f_let_expire missing: still kept, and the
        // first domain's values must not leak into it.
        let d = &resp.attributes.exp_domains[1];
        assert_eq!(d.name, "b&b-example.org");
        assert_eq!(d.expiredate, "2026-09-15 00:00:00");
        assert_eq!(d.f_auto_renew, "N");
        assert_eq!(d.f_let_expire, "");
    }

    #[test]
    fn test_deserialize_domain_all_info_keeps_entities_in_contacts() {
        let xml = r#"<OPS_envelope><body><data_block><dt_assoc>
            <item key="is_success">1</item>
            <item key="attributes">
              <dt_assoc>
                <item key="domain_name">example.com</item>
                <item key="contact_set">
                  <dt_assoc>
                    <item key="owner">
                      <dt_assoc>
                        <item key="first_name">Jane</item>
                        <item key="org_name">Smith &amp; Sons</item>
                        <item key="address1">1 &lt;Main&gt; St</item>
                      </dt_assoc>
                    </item>
                  </dt_assoc>
                </item>
              </dt_assoc>
            </item>
        </dt_assoc></data_block></body></OPS_envelope>"#;

        let resp = deserialize_domain_all_info(xml).unwrap();
        let owner = resp.attributes.contact_set.owner.unwrap();
        assert_eq!(owner.first_name, "Jane");
        assert_eq!(owner.org_name.as_deref(), Some("Smith & Sons"));
        assert_eq!(owner.address1, "1 <Main> St");
    }

    #[test]
    fn test_deserialize_response_rejects_malformed_entity() {
        let xml = r#"<OPS_envelope><body><data_block><dt_assoc>
            <item key="response_text">bad &bogus; entity</item>
        </dt_assoc></data_block></body></OPS_envelope>"#;

        let err = deserialize_response(xml).unwrap_err();
        assert!(matches!(err, OpenSrsError::XmlDeserialize(_)), "{err:?}");
    }

    #[test]
    fn test_content_length_is_bytes() {
        let xml = "test 测试";
        // "test " = 5 bytes, "测试" = 6 bytes (3 bytes per character)
        assert_eq!(calculate_content_length(xml), 11);
    }
}
