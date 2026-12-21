// ML-DSA-44 verification. PK and SIG are the `signature_vector` of
// crates/aptos-crypto/test_vectors/ml_dsa_44_vectors.json: the public key derived from the seed
// 0x000102..1f, and its deterministic pure ML-DSA-44 signature, with an empty context string, on
// "hello aptos". Each rejected input sits beside the golden case, which it changes in one way.

// RUN: publish
module 0x1::ml_dsa_44 {
    const PK: vector<u8> = x"d7b2b47254aae0db45e7930d4a98d2c97d8f1397d1789dafa17024b316e9bec94fc9946d42f19b79a7413bbaa33e7149cb42ed5115693ac041facb988adeb5fe0e1d8631184995b592c397d2294e2e14f90aa414ba3826899ac43f4cccacbc26e9a832b95118d5cb433cbef9660b00138e0817f61e762ca274c36ad554eb22aac1162e4ab01acba1e38c4efd8f80b65b333d0f72e55dfe71ce9c1ebb9889e7c56106c0fd73803a2aecfeafded7aa3cb2ceda54d12bd8cd36a78cf975943b47abd25e880ac452e5742ed1e8d1a82afa86e590c758c15ae4d2840d92bca1a5090f40496597fca7d8b9513f1a1bda6e950aaa98de467507d4a4f5a4f0599216582c3572f62eda8905ab3581670c4a02777a33e0ca7295fd8f4ff6d1a0a3a7683d65f5f5f7fc60da023e826c5f92144c02f7d1ba1075987553ea9367fcd76d990b7fa99cd45afdb8836d43e459f5187df058479709a01ea6835935fa70460990cd3dc1ba401ba94bab1dde41ac67ab3319dcaca06048d4c4eef27ee13a9c17d0538f430f2d642dc2415660de78877d8d8abc72523978c042e4285f4319846c44126242976844c10e556ba215b5a719e59d0c6b2a96d39859071fdcc2cde7524a7bedae54e85b318e854e8fe2b2f3edfac9719128270aafd1e5044c3a4fdafd9ff31f90784b8e8e4596144a0daf586511d3d9962b9ea95af197b4e5fc60f2b1ed15de3a5bef5f89bdc79d91051d9b2816e74fa54531efdc1cbe74d448857f476bcd58f21c0b653b3b76a4e076a6559a302718555cc63f74859aabab925f023861ca8cd0f7badb2871f67d55326d7451135ad45f4a1ba69118fbb2c8a30eec9392ef3f977066c9add5c710cc647b1514d217d958c7017c3e90fd20c04e674b90486e9370a31a001d32f473979e4906749e7e477fa0b74508f8a5f2378312b83c25bd388ca0b0fff7478baf42b71667edaac97c46b129643e586e5b055a0c211946d4f36e675bed5860fa042a315d9826164d6a9237c35a5fbf495490a5bd4df248b95c4aae7784b605673166ac4245b5b4b082a09e9323e62f2078c5b76783446defd736ad3a3702d49b089844900a61833397bc4419b30d7a97a0b387c1911474c4d41b53e32a977acb6f0ea75db65bb39e59e701e76957def6f2d44559c31a77122b5204e3b5c219f1688b14ed0bc0b801b3e6e82dcd43e9c0e9f41744cd9815bd1bc8820d8bb123f04facd1b1b685dd5a2b1b8dbbf3ed933670f095a180b4f192d08b10b8fabbdfcc2b24518e32eea0a5e0c904ca844780083f3b0cd2d0b8b6af67bc355b9494025dc7b0a78fa80e3a2dbfeb51328851d6078198e9493651ae787ec0251f922ba30e9f51df62a6d72784cf3dd205393176dfa324a512bd94970a36dd34a514a86791f0eb36f0145b09ab64651b4a0313b299611a2a1c48891627598768a3114060ba4443486df51522a1ce88b30985c216f8e6ed178dd567b304a0d4cafba882a28342f17a9aa26ae58db630083d2c358fdf566c3f5d62a428567bc9ea8ce95caa0f35474b0bfa8f339a250ab4dfcf2083be8eefbc1055e18fe15370eecb260566d83ff06b211aaec43ca29b54ccd00f8815a2465ef0b46515cc7e41f3124f09efff739309ab58b29a1459a00bce5038e938c9678f72eb0e4ee5fdaae66d9f8573fc97fc42b4959f4bf8b61d78433e86b0335d6e9191c4d8bf487b3905c108cfd6ac24b0ceb7dcb7cf51f84d0ed687b95eaeb1c533c06f0d97023d92a70825837b59ba6cb7d4e56b0a87c203862ae8f315ba5925e8edefa679369a2202766151f16a965f9f81ece76cc070b55869e4db9784cf05c830b3242c8312";
    const SIG: vector<u8> = x"7c5f5911e16a4e1ee4758ff296c69b334f29b593079013d784d029aee7baf8c549081d114b1909712668200b9e6cc4b3d5e401c6b80e88c4cc8ac7ea35f1e151d83f50866e31b03a765d181922a3837d500e190934cf287f6208baf0d10290aeaaa4d8e74e1b2ce56330aea92aafabd487e6b1f4ddecda42f6cb1f212d2c60d889843bed7dde26dcdaafc3edf7b77ba9f24a2224dd6a9010358ac5aeb9fe74747ebe7c037a214c19ade53aab50061d804861439df5f78c75aa8ea0429ca5b21f084bee959ad9d5b94537b013f28285fe249eed63204e82f59cc28c7b457055b8ba7d049ed7fbaa2f420a06eebda14b60203059b16862bdc79815899b3d3decaadc1fcbe2ef468bea2cb59a25714f6653b8e24b15b74edd7bdfe6fa98444d1765299fd947b9bbf13f314dd93ed2ae7161c4d94a0ae89db52a0995925df79bb4c9cde14692c7acfc8eb2e452d820c34f8ce9046c1fad13ab6fcee0d46c8d21e6e951ee5a18e330cd4e8fe021e1a0ab74ae06d7be876ec353715f1c9a518afff8305c9f9c99afd9365fb5d9346ebab355c94c50c8ee30aaf2177853b3160e81f52d1e3cf71e13968ed8b3916bcdd82f789cbc8b261d3e1d1d48b8837fab3e85102bd5118ca235969695cfd000435fb0c3405961fba64ac893d136072493ea8cc9a1fe24c5a0d8887ccdf3b460fcc49266d83b137e09902d28cc996c08861792cdbb6cb3c4a18d2c7e1fd18e0186845583278cdcd89a8f8df504dea917d7f2100ce6587b13f93b1d94ec3b8a58fb75d5a36563909c3ea794ac4b6083c947c55651b9196f258c33efd46a7d8a5a8414f1df2776f348c748016a6b187cdb2f1c18681821efcdfb468fa2b1ec08e9300afa6b6f108ca59a7d968aa9a74da9a23c1683b157b9707a9119ffc687d4b15ba9172254b52233b3a8203feb336682873ca40e264c6ceed10e0a100208bd5a0769be7ca8c700edcb6391710fd838a1f822e3c9945f20ea0b03b6d5b3d8a2ab2faa9b9603087d599598f7e65b7caa4c8eeef6e89f30a69bdb366211d55b01938c8eb045ad5e59c0ff77a5206dc684fdeae834bf5b0b8f4f59d1a4351d0744de330ceb925e130755a76967c64e921a81ff5b1c9b3adec5017bbc5c2c0cd7304b6bab1e16c85645fce73bd206ca64e5fe1c0a529e4fdbe3b82086cd4c06e398b465a32d758f8859080bdd98f8a1f063dbd39b2213f3a9235e3b7967a64237798b3cdc7552f80e10dd55b3c65b0ac3235bf851760cce62bdde24ab88336f7953765c5a87e7fa9893da83fde3d5531a755ece40cb5ead6f7c56b3774bfe121d37dd749070f72f0a5a724ef8698f848402aa4e89276e338fb580013a4839e7106bbc65bf0823f278b079ab46dafa3745c5ab775f1b53f747e6858eceb95873a26efd6cde3e9fa267f041cbc9c1132d59013ed71efa08291603ba5053dffeee55ddef37556b5fad38eb5eb9ecc4f1d7a9d0efd484c140b51d4d3b073302372afd34aa54f956de14dde8cbc5ebd05852eb81bc62a0ab3db533d71959d81fb7c8fbf1f4d3fa0b73f029bd4ea069a7f98bc77c46cfe0d7d0443638f7f4fd43b789f1fd57bbffd5304346be54a4fd04c23fac8c174de18895c9657893a6d7235c85400281695f2393bc48a66a4075f5157b89dadabcb721c341e9926be3af6d906969afbe08c54be128778c29c0e8c60462a3932cafd704f89d82f7aa86d5ac96524021802b276536b161c8ee95d145814f5bfacc9372f373069019bc8a3719461912fb5e2206491f5e140a292d5df5e3358a5072051d2c5724dc9953e36afd853abd075fe7cdac7c13c625a207ce1799b0110db2e41f0134ae2bc302f9cfaa8b766972c8fa916e85d2de2065778dd1839fb635511a8d48121e18906c586c2738658464e9cc588b2b58a728e7d10ef0185631919de6869427f67e0807d448a94f522181f8b4fa394559954dff7a1388ada4617a12ac7d8ad837a52664e1bccf948c4ca3b739f6a2f117528cd54fcdd966cfef1dd5a996e2b4e8ce4112d178b058a83009f6cffb5028660d8c5e0d46794e75ba0fd2e3d0aa97adcb925a73ba2815a552e6d9647a7bb467d87406408eb3198db215ca2926d7b5e3e449e13f16a910f3500c0a397961ad774144f36f6ef7ef38ba21d2814346ad8eb1776b5bb052e171ff3d1d2980f38ba9eb47d8b49f8f8c2349b22ff954c2abdd103ee078f117590f50cbf2dc190ffb86b810e8bc050fcd7db1f4f0f350b7b153f9624f2870fea8e8c4eba67e2507d06acfd9dbb2d9c0e5ece2b97e8e35d4b6585d71e90c8ea1b16a04b4640999d586dc40145c2b206b9ff69e50e03a9f5df14a60b59d373201383e100f42df8e54818b4f0083b7df5268da6982c7ec982dda5a37eaa3c18e77d2c5466c97f119d11d8c018d5b95180a7cb4c7320b306dbd9276755cdd0fad02a0ba79fbeeb590e2d13aaf9e1e79bb9326795f3f7d0749b6ca34c01f2e4b2ec1753597c9af306b43329d522d8e7ffd4c57850b6cbe6fd53ad2f4b6e6710f8c06bf77fe4dbf3844563c195f693b6edb5efd4a7d8742aa1cf618339ddeffcae148cdb15d87d6969065af6f687442b42a6133aaf2b2bbf63ca46039896a91ea09d0e9544bf0659fe1ec1339b59076f42b0e2e141cd978be54cf7598c6f048ddc32a2558de88a537c40900d0e9c9fab943749ba675253ed01991e5db0b5250692d807ecef972f6d05de338962dde6ac06b0fb9af03f03d6ac98d105d121dbcd70fad248d114f199c9adb01196a59bed861c241935b0a657af9c36b406e8328c38c329da57f31a2e807c3cb74e2e0cbb418d3df7e4fcaaea4429d422570ecba8ad7c1924d3b7987916db064eca3d6ed8809b3994f0f507f782a11df5d8a4a3050a88c64d6fd03294c67092de778b8d491fc214b3eca5e9962f959a532ddc0a04b05de4224a4855915b2c1513acbd8a069054adbd89250df669655fb785be953b1c901c1bb132eafcb09e70d043ca74a78c83a0b12824ff2c8f3d2441dba27b69659b9060711fbbfdcd066a1f1535aeab03fcacd4340a278ca4bbfaa71358c8a997de77561f28527eaaa0933ef2cbb98507027eee24d81326e48532c7c906e2e9d2ed5501db34cfc11acc7233729937caac6103d5ce6ee5d8163591cc987114f458be084e9524eac0293407b1f03c014517c02c69532b178d547bef567ba68aefc7b0612af5628418714441e9d22a723b2b9144d0ee77f94d3ef0dd93bf0b2adfc609272854f63d89a2d2b3a303a3c4959e7171599ad04bdf50cd591872432434c4e54647e92b4d4d5dd05161f434e57585d777d9fa3bcc2c502030819274144536471727392a7b3b8d4e20c11171a2e425f677f8b8cc2c6c9d4ef0000000000000000000000000000000000000d1c2e3e";
    const MSG: vector<u8> = b"hello aptos";

    native fun signature_verify_internal(
        signature: vector<u8>,
        public_key: vector<u8>,
        message: vector<u8>,
    ): bool;

    public fun verify_other_message(): (bool, bool, bool) {
        (
            signature_verify_internal(SIG, PK, MSG),
            signature_verify_internal(SIG, PK, b"hello aptos!"),
            signature_verify_internal(SIG, PK, b""),
        )
    }

    // Byte 100 is in the packed z, byte 2419 in the hint.
    public fun verify_flipped_signature_byte(): (bool, bool, bool) {
        let in_z = SIG;
        let byte = &mut in_z[100];
        *byte = *byte ^ 1;
        let in_hint = SIG;
        let byte = &mut in_hint[2419];
        *byte = *byte ^ 1;
        (
            signature_verify_internal(SIG, PK, MSG),
            signature_verify_internal(in_z, PK, MSG),
            signature_verify_internal(in_hint, PK, MSG),
        )
    }

    // Every 1312-byte string decodes to a public key, so the flipped key parses and then fails.
    public fun verify_flipped_public_key_byte(): (bool, bool) {
        let pk = PK;
        let byte = &mut pk[0];
        *byte = *byte ^ 1;
        (signature_verify_internal(SIG, PK, MSG), signature_verify_internal(SIG, pk, MSG))
    }

    public fun verify_signature_wrong_length(): (bool, bool, bool) {
        let short = SIG;
        short.pop_back();
        let long = SIG;
        long.push_back(0);
        (
            signature_verify_internal(SIG, PK, MSG),
            signature_verify_internal(short, PK, MSG),
            signature_verify_internal(long, PK, MSG),
        )
    }

    public fun verify_public_key_wrong_length(): (bool, bool, bool) {
        let short = PK;
        short.pop_back();
        let long = PK;
        long.push_back(0);
        (
            signature_verify_internal(SIG, PK, MSG),
            signature_verify_internal(SIG, short, MSG),
            signature_verify_internal(SIG, long, MSG),
        )
    }

    public fun verify_empty_inputs(): (bool, bool) {
        (
            signature_verify_internal(b"", PK, MSG),
            signature_verify_internal(SIG, b"", MSG),
        )
    }
}

// RUN: execute 0x1::ml_dsa_44::verify_other_message
// CHECK: results: true, false, false

// RUN: execute 0x1::ml_dsa_44::verify_flipped_signature_byte
// CHECK: results: true, false, false

// RUN: execute 0x1::ml_dsa_44::verify_flipped_public_key_byte
// CHECK: results: true, false

// RUN: execute 0x1::ml_dsa_44::verify_signature_wrong_length
// CHECK: results: true, false, false

// RUN: execute 0x1::ml_dsa_44::verify_public_key_wrong_length
// CHECK: results: true, false, false

// RUN: execute 0x1::ml_dsa_44::verify_empty_inputs
// CHECK: results: false, false
