/**
 * A real TestBox BDD spec, written the way users write them. It is a parse target now and, once the
 * parser and the runtime are there, a spec that MatchBox runs.
 */
component extends="testbox.system.BaseSpec" {

	function run() {
		describe( "MatchBox running TestBox", function() {

			it( "does arithmetic", function() {
				expect( 1 + 1 ).toBe( 2 );
			} );

			it( "keeps struct keys case insensitive", function() {
				var data = { name : "MatchBox" };
				expect( data.NAME ).toBe( "MatchBox" );
			} );

			it( "throws what it is asked to", function() {
				expect( function() {
					throw( type = "Custom", message = "boom" );
				} ).toThrow( "Custom" );
			} );

		} );
	}

}
