use super::*;

const DOCS: &str = include_str!("../../../../../docs/http.md");

#[test]
fn a_path_leads_to_one_route_and_its_names() {
    let (route, names) = find(&GET, "/v1/agents/a%2Fb/values/%40x").unwrap();
    assert!(matches!(route, Get(_)));
    assert_eq!(names, ["a/b".into(), "@x".into()]);
    let code = |method, path| find(&method, path).map(|_| ()).unwrap_err().code;
    for path in [
        "/",
        "/v1",
        "/v1/agents/",
        "/v1/agents//why",
        "/v1/agents/a/why/",
        "/v2/agents",
    ] {
        assert_eq!(code(GET, path), Code::NoRoute, "{path}");
    }
    assert_eq!(code(GET, "/v1/agents/%zz"), Code::BadRequest);
    assert_eq!(code(PUT, "/v1/agents"), Code::WrongMethod);
    assert_eq!(methods("/v1/agents/anna"), "GET, DELETE");
}

#[test]
fn no_two_routes_take_the_same_requests() {
    for (index, (method, pattern, _)) in ROUTES.iter().enumerate() {
        let path = pattern.replace('*', "name");
        let fits =
            |other: &&(Method, &str, Route)| other.0 == *method && names(other.1, &path).is_some();
        assert_eq!(
            ROUTES.iter().filter(fits).count(),
            1,
            "{method} {pattern} at {index}"
        );
    }
}

#[test]
fn every_route_is_documented() {
    let words: Vec<&str> = DOCS.split([' ', '\n', '`', '?']).collect();
    for (method, pattern, _) in ROUTES {
        let mut pairs = words.windows(2);
        let is_there =
            pairs.any(|pair| pair[0] == method.as_str() && names(pattern, pair[1]).is_some());
        assert!(is_there, "{method} {pattern}");
    }
}
